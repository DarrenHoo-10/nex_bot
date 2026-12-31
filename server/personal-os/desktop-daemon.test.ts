import {
  createCipheriv,
  randomBytes,
} from "node:crypto";
import type { ChildProcess } from "node:child_process";
import {
  closeSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  unlinkSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it } from "vitest";
import { inspectInstallProfilesForHandoff } from "./update-coordinator.ts";
import { CoreStore } from "./store.ts";
import { matchesMacHandoffProbe } from "./mac-handoff-probe.ts";
import { DeviceGateway } from "./devices.ts";
import {
  DaemonLockError,
  isStopDesired,
  isUnscopedUserStopDeadlock,
  needsCleanupOnly,
  ProfileLockManager,
  UNSCOPED_STOP_LEDGER_REASON,
  type LockEnvironment,
} from "./daemon-locks.ts";
import {
  authorizePeer,
  canNarrowTier,
  DaemonIpcClient,
  DaemonIpcServer,
  isOpAllowedForTier,
  MAX_UNIX_SOCKET_UTF8_BYTES,
  resolveSafeUnixSocketPath,
  type PeerAuthPolicy,
  type PeerIdentity,
} from "./daemon-ipc.ts";
import {
  buildRuntimeManifest,
  RUNTIME_MANIFEST_FILENAME,
  stageRuntimeAtomically,
  verifyRuntimeDirectory,
} from "./runtime-manifest.ts";
import {
  createDpapiSafeStorage,
  isDpapiEnvelope,
  migrateWindowsProfileToDpapi,
  unwrapDpapiEnvelope,
  type DpapiCodec,
} from "./win-dpapi-migration.ts";
import {
  createAesKeySafeStorage,
  defaultCoreRequest,
  NexBotDesktopDaemon,
  prepareDaemonIpcEndpoint,
  type CoreRequestFn,
} from "./desktop-daemon.ts";
import {
  attemptStoppedDaemonStartupResume,
  ClientDaemonController,
  canRepairDefaultInstallProfile,
  createAuthoritativeSessionApplier,
  createWindowsLogoutCoordinator,
  createWindowsQuitCoordinator,
  DAEMON_LOG_MAX_BYTES,
  hasAnyActiveProfileForInstall,
  isSessionVersionNewerOrEqual,
  listInstallProfilesStrict,
  openDaemonLogFd,
  probeSelfCodeSignature,
  promptWindowsQuitChoice,
  registerInstallProfile,
  repairDefaultInstallProfile,
  resolveClientInstallEntry,
  resolveRequireCodeSignature,
  runUninstallStopHeadless,
  spawnClientDaemon,
  STOPPED_RESUME_NETWORK_ERROR,
  verifyPackagedRuntimeBeforeImport,
} from "../../electron/nex-client-daemon.mjs";
import {
  loadTrustedRuntimeAnchor,
  stageRuntimeAtomicallyTrusted,
  verifyRuntimeDirectoryTrusted,
} from "../../electron/runtime-manifest-verify.mjs";
import { CliAgentBridge } from "./cli-agents-node/bridge.ts";
import { FakeHc } from "./cli-agents-node/fake-hc.ts";
import { hcSocketPath } from "./cli-agents-node/hc.ts";
import { CliLocalStore } from "./cli-agents-node/local-store.ts";
import { currentOsUser, deriveScopeKey } from "./cli-agents-node/ownership.ts";
import { verifyAndCleanPersistedNodeCalls, type DeviceNode } from "./node.ts";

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
    return `\\\\.\\pipe\\nexbot-test-${process.pid}-${name}-${randomBytes(4).toString("hex")}`;
  }
  return path.join(dir, `${name}.sock`);
}

function makeRoundTripDpapiCodec(): DpapiCodec {
  const magic = Buffer.from("FAKE-DPAPI:", "ascii");
  return {
    protect: (plaintext: Buffer) => Buffer.concat([magic, Buffer.from(plaintext).reverse()]),
    unprotect: (ciphertext: Buffer) => {
      if (!ciphertext.subarray(0, magic.length).equals(magic)) {
        throw new Error("Invalid DPAPI ciphertext");
      }
      return Buffer.from(ciphertext.subarray(magic.length)).reverse();
    },
  };
}

function makeFakeLegacySafeStorage() {
  const prefix = Buffer.from("v10-legacy:", "ascii");
  return {
    isEncryptionAvailable: () => true,
    encryptString: (text: string) => Buffer.concat([prefix, Buffer.from(text, "utf8")]),
    decryptString: (bytes: Buffer) => {
      if (!bytes.subarray(0, prefix.length).equals(prefix)) {
        throw new Error("Not a legacy OSCrypt blob");
      }
      return bytes.subarray(prefix.length).toString("utf8");
    },
  };
}

async function waitUntil(
  check: () => Promise<boolean> | boolean,
  timeoutMs = 3_000,
  label = "condition",
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await check()) return;
    await new Promise((r) => setTimeout(r, 15));
  }
  throw new Error(`Timed out after ${timeoutMs}ms waiting for: ${label}`);
}

interface TestNodeOptions {
  shutdownBehavior?: (opts: { stopOwnedCli?: boolean }) => Promise<{
    verified: boolean;
    activeCallsAborted: number;
    approvalsClosedGone: number;
    cliCleanup: {
      stopped: string[];
      failed: Array<{ address: string; detail: string; launchId?: string }>;
      unverified: Array<{ launchId: string; address: string | null; detail: string }>;
      hcListStatus?: "verified" | "unavailable" | "not_probed";
      runtimesStatus?: "verified" | "unverified";
    } | null;
    unverifiedCommands: number[];
    dbCloseUnverified?: boolean;
  }>;
  closeImpl?: () => Promise<void>;
  unknownCalls?: Array<Record<string, unknown>>;
}

function makeTestDeviceNode(opts: TestNodeOptions = {}): {
  node: DeviceNode;
  close(): Promise<void>;
  stopAllCalls: number;
  shutdownCalls: Array<{ stopOwnedCli?: boolean }>;
  configured: Array<Record<string, unknown>>;
} {
  const state = {
    stopAllCalls: 0,
    shutdownCalls: [] as Array<{ stopOwnedCli?: boolean }>,
    configured: [] as Array<Record<string, unknown>>,
    deviceId: "",
  };
  const commands = new Set<ChildProcess>();
  const fakeNode = {
    commands,
    computer: { available: () => true },
    sendNexBotInfo: () => {},
    bridge: {
      getScopeKey: () => "scope-test-1",
      activeSessionCount: () => 0,
      pendingApprovalCount: () => 0,
      openOwnedProvenance: () => [],
      stopAllOwned: async () => {
        state.stopAllCalls += 1;
        return { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const };
      },
      closePendingApprovalsGone: () => 0,
      notifyNetworkChange: () => {},
      notifySystemWake: () => {},
    },
    configure(cfg: Record<string, unknown>) {
      state.configured.push(cfg);
      if (typeof cfg.deviceId === "string") state.deviceId = cfg.deviceId;
    },
    reconcile() {},
    publicState: () => ({
      connected: true,
      status: "已连接",
      deviceId: state.deviceId,
      cliAgents: { hc: "ready", engines: [] },
      unknownCalls: opts.unknownCalls ?? [],
      activeCalls: 0,
    }),
    shutdownAndCleanup: async (callOpts: { stopOwnedCli?: boolean }) => {
      state.shutdownCalls.push(callOpts);
      if (callOpts.stopOwnedCli) state.stopAllCalls += 1;
      if (opts.shutdownBehavior) return opts.shutdownBehavior(callOpts);
      return {
        verified: true,
        activeCallsAborted: 0,
        approvalsClosedGone: 0,
        cliCleanup: callOpts.stopOwnedCli
          ? { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }
          : null,
        unverifiedCommands: [],
      };
    },
    close: async () => {
      if (opts.closeImpl) await opts.closeImpl();
    },
  } as unknown as DeviceNode;

  return {
    node: fakeNode,
    close: async () => {
      if (opts.closeImpl) await opts.closeImpl();
    },
    get stopAllCalls() {
      return state.stopAllCalls;
    },
    get shutdownCalls() {
      return state.shutdownCalls;
    },
    get configured() {
      return state.configured;
    },
  };
}

describe("Stage 2: Dual locks, IPC-offline stop & cleanup-only recovery (F01 / R03)", () => {
  it("allows control.lock stop submission while runtime.lock is held and prevents old seq from overwriting newer stop", async () => {
    const profileDir = makeTempDir("nex-locks-");
    const env: LockEnvironment = {
      platform: "linux",
      bootSession: () => "boot-1",
      isProcessAlive: (pid: number) => pid === process.pid,
      readProcessCreateTime: async () => "Mon Jan 1 00:00:00 2026",
    };
    const locks = new ProfileLockManager(profileDir, env);

    const runtimeLock = await locks.acquireRuntimeLock();
    cleanups.push(() => { runtimeLock.release(); });

    // Second runtime.lock acquisition MUST fail while first is alive.
    await expect(locks.acquireRuntimeLock()).rejects.toThrow(/already held/i);

    // GUI / uninstaller can still submit a stop intent under short-held control.lock!
    const stop1 = await locks.submitStopIntent({ targetState: "stopped_by_user", reason: "ipc_offline" });
    expect(stop1.stage).toBe("stop_recorded");
    expect(stop1.ledger.commandSeq).toBe(1);
    expect(stop1.ledger.desiredState).toBe("stopping");
    expect(stop1.ledger.pendingCleanup).toEqual([]);
    // Even with an EMPTY pendingCleanup list, needsCleanupOnly MUST be true (F01).
    expect(needsCleanupOnly(stop1.ledger)).toBe(true);
    expect(isStopDesired(stop1.ledger)).toBe(true);

    // A second stop intent advances commandSeq to 2.
    const stop2 = await locks.submitStopIntent({ targetState: "stopped_by_user", reason: "second_stop" });
    expect(stop2.ledger.commandSeq).toBe(2);

    // Recording completion for older commandSeq=1 MUST NOT satisfy commandSeq=2!
    const staleComplete = await locks.recordCleanupProgress(runtimeLock, 1, {
      phase: "verified",
      reason: "old_seq_finished",
    });
    expect(staleComplete.superseded).toBe(true);
    expect(needsCleanupOnly(staleComplete.ledger)).toBe(true);
    expect(staleComplete.ledger.desiredState).toBe("stopping");

    // Partial unknown for seq=2 MUST NOT mark cleanup verified.
    const partial = await locks.recordCleanupProgress(runtimeLock, 2, {
      phase: "partial_unknown",
      unverifiedTargets: [{ kind: "herdr_terminal", id: "launch-1", reason: "cannot inspect pid" }],
    });
    expect(partial.stage).toBe("cleanup_partial_unknown");
    expect(needsCleanupOnly(partial.ledger)).toBe(true);

    // Verified completion for seq=2 transitions cleanly to stopped_by_user.
    const verified = await locks.recordCleanupProgress(runtimeLock, 2, {
      phase: "verified",
      reason: "all_owned_exited",
    });
    expect(verified.stage).toBe("cleanup_verified");
    expect(verified.ledger.desiredState).toBe("stopped_by_user");
    expect(verified.ledger.cleanupCompletedSeq).toBe(2);
    expect(needsCleanupOnly(verified.ledger)).toBe(false);

    // `--auto-relaunch` MUST NEVER revive a `stopped_by_user` profile (R03 / S2.37).
    const autoResume = await locks.submitResumeActive({
      loginGeneration: 2,
      interactiveUserAction: false,
      autoRelaunch: true,
    });
    expect(autoResume.resumed).toBe(false);
    expect(autoResume.reason).toBe("non_interactive_blocked");
    expect(locks.readDesiredState().desiredState).toBe("stopped_by_user");
  });

  it("cleanup-only re-derives scope for target account A, never stops foreign account B, and rejects missing/unreadable scope (S2.02 / F01)", async () => {
    const profileDir = makeTempDir("nex-cleanup-only-");
    const masterKey = randomBytes(32);
    const safeStorage = createAesKeySafeStorage(masterKey);

    // Seed TWO distinct accounts A (with a WRONG stale scopeKey hint!) and B under devices/
    const wsA = path.join(profileDir, "devices", "ws-account-a");
    const nodeA = path.join(wsA, "node");
    mkdirSync(nodeA, { recursive: true });
    writeFileSync(
      path.join(wsA, "binding.bin"),
      safeStorage.encryptString(
        JSON.stringify({
          deviceId: "dev-A",
          token: "dev-tok-A",
          origin: "https://core.example.com",
          workspaceCoreId: "core-ws-A",
          credentialId: "cred-A",
          scopeKey: "wrong-stale-hint",
        }),
      ),
    );
    const wsB = path.join(profileDir, "devices", "ws-account-b");
    const nodeB = path.join(wsB, "node");
    mkdirSync(nodeB, { recursive: true });
    writeFileSync(
      path.join(wsB, "binding.bin"),
      safeStorage.encryptString(
        JSON.stringify({
          deviceId: "dev-B",
          token: "dev-tok-B",
          origin: "https://core.example.com",
          workspaceCoreId: "core-ws-B",
          credentialId: "cred-B",
        }),
      ),
    );

    const expectedScopeA = deriveScopeKey(
      {
        osUser: currentOsUser(),
        profileDir: nodeA,
        origin: "https://core.example.com",
        workspaceCoreId: "core-ws-A",
        deviceId: "dev-A",
      },
      process.platform,
    ).scopeKey;

    // Simulate crash right after writing stopping intent for account A (pendingCleanup is still EMPTY!).
    const locks = new ProfileLockManager(profileDir);
    await locks.submitStopIntent({
      targetState: "stopped_by_user",
      scopeKey: expectedScopeA,
      reason: "crashed_before_list",
    });

    let requestCalls = 0;
    let createNodeCalls = 0;
    const observedScopes: Array<{ origin: string; workspaceCoreId: string; deviceId?: string }> = [];
    let stopAllOwnedCalls = 0;

    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "cleanup-only"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: async () => {
        requestCalls += 1;
        return {};
      },
      createNode: () => {
        createNodeCalls += 1;
        return makeTestDeviceNode();
      },
      createCleanupBridge: () =>
        ({
          setScope: (origin: string, workspaceCoreId: string, extra?: { deviceId?: string }) => {
            observedScopes.push({ origin, workspaceCoreId, deviceId: extra?.deviceId });
          },
          stopAllOwned: async () => {
            stopAllOwnedCalls += 1;
            return { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const };
          },
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
    });
    cleanups.push(() => daemon.releaseAndClose());

    const started = await daemon.start();
    expect(started.mode).toBe("cleanup_only");
    expect(started.verified).toBe(true);
    expect(requestCalls).toBe(0);
    expect(createNodeCalls).toBe(0);
    // ONLY account A was cleaned; foreign account B had ZERO stops!
    expect(stopAllOwnedCalls).toBe(1);
    expect(observedScopes).toEqual([
      { origin: "https://core.example.com", workspaceCoreId: "core-ws-A", deviceId: "dev-A" },
    ]);
    expect(started.ledger.desiredState).toBe("stopped_by_user");
    expect(started.ledger.cleanupOutcome).toBe("verified");
    expect(needsCleanupOnly(started.ledger)).toBe(false);

    // Unreadable binding.bin with local state MUST NOT be swept blindly and MUST keep cleanup unverified (S2.02)!
    const wsUnreadable = path.join(profileDir, "devices", "ws-corrupt");
    const nodeUnreadable = path.join(wsUnreadable, "node");
    mkdirSync(nodeUnreadable, { recursive: true });
    writeFileSync(path.join(wsUnreadable, "binding.bin"), Buffer.from("not-valid-ciphertext"));
    writeFileSync(path.join(nodeUnreadable, "cli-agents.db"), "corrupt");
    await locks.submitStopIntent({
      targetState: "stopped_by_user",
      scopeKey: expectedScopeA,
      reason: "second_stop_with_corrupt_ws",
    });
    const daemon2 = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "cleanup-corrupt"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => ({ stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
    });
    cleanups.push(() => daemon2.releaseAndClose());
    const started2 = await daemon2.start();
    expect(started2.mode).toBe("cleanup_only");
    expect(started2.verified).toBe(false);
    expect(started2.ledger.unverifiedTargets.some((u) => u.kind === "scope_unverifiable")).toBe(true);
  });
});

describe("Stage 2: Cross-pair credentialId conditional revoke (F02)", () => {
  it("rejects late self-revoke from an older pairing on the same deviceId and only revokes matching credentialId", () => {
    const dir = makeTempDir("nex-f02-");
    const store = new CoreStore(dir, randomBytes(32), "test-core-token");
    cleanups.push(() => store.close());
    const gateway = new DeviceGateway(store, () => {});
    cleanups.push(() => gateway.close());

    const machineId = "machine-unique-12345678";
    const first = gateway.pair("My Mac", "sess-1", "macos", machineId);
    expect(first.credentialId).toBeTruthy();

    // Re-pair same machine in the same login: deviceId is reused, generation resets to 1, credentialId is NEW!
    const second = gateway.pair("My Mac", "sess-1", "macos", machineId);
    expect(second.deviceId).toBe(first.deviceId);
    expect(second.credentialId).toBeTruthy();
    expect(second.credentialId).not.toBe(first.credentialId);

    // bindingStatus reports the active second credentialId.
    expect(gateway.bindingStatus(first.deviceId)).toMatchObject({
      deviceId: first.deviceId,
      status: "bound",
      credentialId: second.credentialId,
    });

    // Late self-revoke carrying OLD credentialId MUST fail with credential_mismatch and leave second bound!
    expect(
      gateway.revoke(first.deviceId, { selfRevoke: true, expectedCredentialId: first.credentialId }),
    ).toEqual({ revoked: false, reason: "credential_mismatch" });
    expect(gateway.bindingStatus(first.deviceId)?.status).toBe("bound");

    // Self-revoke without proof MUST fail with proof_required (never falls back to unconditional delete).
    expect(gateway.revoke(first.deviceId, { selfRevoke: true })).toEqual({
      revoked: false,
      reason: "proof_required",
    });
    expect(gateway.bindingStatus(first.deviceId)?.status).toBe("bound");

    // Self-revoke carrying the CURRENT active credentialId succeeds.
    expect(
      gateway.revoke(first.deviceId, { selfRevoke: true, expectedCredentialId: second.credentialId }),
    ).toEqual({ revoked: true });
    expect(gateway.bindingStatus(first.deviceId)).toMatchObject({
      status: "revoked",
      credentialId: null,
    });
  });
});

describe("Stage 2: Running revocation monitor, Daemon token authority & 4-tier IPC (R05 / R06 / R11)", () => {
  it.each(["attach", "cold", "switch", "changed-binding", "linked"] as const)(
    "keeps Windows early revocation isolated from newer sessions: %s", async scenario => {
      const { createHash } = await import("node:crypto");
      const profileDir = makeTempDir("nex-win-revoke-");
      const safeStorage = createAesKeySafeStorage(randomBytes(32));
      const origin = "http://127.0.0.1:9999";
      const session = { origin, sessionId: "session-A", coreId: "core", token: "A", expiresAt: Date.now() + 3600000 };
      const workspaceCoreId = "workspace-A", deviceId = "device-A";
      const hash = createHash("sha256").update(JSON.stringify([origin, session.coreId, "workspace", workspaceCoreId])).digest("hex");
      const folder = path.join(profileDir, "devices", hash);
      const nodeDir = path.join(folder, "node");
      mkdirSync(nodeDir, { recursive: true });
      const { scopeKey } = deriveScopeKey({ osUser: currentOsUser(), profileDir: nodeDir, origin, workspaceCoreId, deviceId }, "win32");
      const binding = { origin, sessionId: session.sessionId, workspaceCoreId, deviceId, scopeKey, token: "local", credentialId: "old" };
      const writeBinding = () => writeFileSync(path.join(folder, "binding.bin"), safeStorage.encryptString(JSON.stringify(binding)));
      writeBinding();
      const foreign = path.join(profileDir, "devices", "unrelated", "node");
      mkdirSync(foreign, { recursive: true });
      writeFileSync(path.join(foreign, "..", "binding.bin"), safeStorage.encryptString(JSON.stringify({
        ...binding, sessionId: "session-B", deviceId: "device-B", scopeKey: "foreign",
      })));
      const marker = path.join(foreign, "cli-agents.db");
      writeFileSync(marker, "untouched");
      let resume!: () => void;
      const gate = new Promise<void>(resolve => { resume = resolve; });
      let requested = false;
      const daemon = new NexBotDesktopDaemon({
        profileDir, platform: "win32", safeStorage, fixtureMode: true,
        ipcEndpoint: makeTestIpcEndpoint(profileDir, "revoke"), ipcPolicy: { platform: "win32" },
        request: async (_origin, route, _body, token) => {
          if (token === "B") throw new Error("offline fixture");
          if (route === "/api/session") return { authenticated: true, ...session };
          if (route === "/api/state") {
            requested = true;
            await gate;
            return { sync: { coreId: workspaceCoreId }, devices: [{ id: deviceId, status: "bound", credential_id: "new" }] };
          }
          throw new Error("unexpected request");
        },
      });
      // Run the actual dispatcher and lock protocol without starting a Windows pipe or a real device.
      daemon["runtimeLock"] = await daemon.locks.acquireRuntimeLock();
      cleanups.push(() => { resume(); return daemon.releaseAndClose(); });
      const attach = (s: typeof session) => daemon["handleIpcRequest"]({ id: 1, tier: "gui_trusted" } as never,
        "set_session", { session: s, interactive: true, isNewLogin: true });
      if (scenario === "attach") {
        const record = { ...session, loginGeneration: 1, tokenVersion: 1 };
        Object.assign(daemon, { sessionRecord: record, sessionState: "active" });
        await daemon.locks.submitResumeActive({ ...record, scopeKey, interactiveUserAction: true });
      }
      expect(await attach(session)).toMatchObject({ accepted: true });
      await waitUntil(() => requested, 3000, "state lookup");
      if (scenario === "attach") expect(daemon.locks.readDesiredState().scopeKey).toBe(scopeKey);
      if (scenario === "switch") {
        expect(await attach({ ...session, token: "B", sessionId: "session-B" })).toMatchObject({ accepted: true });
      }
      if (scenario === "changed-binding") {
        binding.scopeKey = "forged";
        writeBinding();
      }
      if (scenario === "linked") {
        renameSync(folder, path.join(profileDir, "foreign"));
        symlinkSync(path.join(profileDir, "foreign"), folder, process.platform === "win32" ? "junction" : "dir");
      }
      resume();
      await daemon["connectQueue"];
      const ledger = daemon.locks.readDesiredState();
      if (scenario === "switch") {
        expect(ledger).toMatchObject({ desiredState: "active", loginGeneration: 2, scopeKey: null });
        expect(daemon["sessionRecord"]?.sessionId).toBe("session-B");
      } else if (scenario === "linked") {
        expect(ledger.desiredState).toBe("active");
        expect(daemon["acceptingWork"]).toBe(false);
        expect(daemon["deviceError"]).not.toBe("");
      } else if (scenario === "changed-binding") {
        expect(ledger).toMatchObject({ targetStopState: "revoked", scopeKey: null, cleanupOutcome: "partial_unknown" });
      } else {
        expect(ledger).toMatchObject({ desiredState: "revoked", scopeKey, cleanupOutcome: "verified" });
        expect(ledger.stopCondition).toBeFalsy();
      }
      expect(readFileSync(marker, "utf8")).toBe("untouched");
    },
  );

  it("keeps an unscoped Windows revocation blocked without independent evidence of exit", async () => {
    const profileDir = makeTempDir("nex-win-unscoped-");
    const devices = path.join(profileDir, "devices");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const makeDaemon = () => new NexBotDesktopDaemon({
      profileDir, platform: "win32", safeStorage, fixtureMode: true, cleanupOnly: true,
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "cleanup"), ipcPolicy: { platform: "win32" },
      request: async () => { throw new Error("no network permitted"); },
    });
    for (const name of ["first", "second"]) {
      mkdirSync(path.join(devices, name, "node"), { recursive: true });
      writeFileSync(path.join(devices, name, "node", "cli-agents.db"), name);
    }
    const daemon = makeDaemon();
    await daemon.locks.submitStopIntent({ targetState: "revoked" });
    expect(await daemon.start()).toMatchObject({ mode: "cleanup_only", verified: false });
    const inspect = () => inspectInstallProfilesForHandoff({ listProfilesStrict: () => ({ ok: true, profiles: [profileDir] }) });
    expect(await inspect()).toMatchObject({ canProceed: false, reason: "profile_scope_unverified" });
    expect(await daemon.locks.submitResumeActive({ loginGeneration: 2, interactiveUserAction: true }))
      .toMatchObject({ resumed: false, reason: "cleanup_pending" });
    // Only the isolated test fixture simulates an operator archiving inactive data.
    const archive = path.join(profileDir, "offline-backup");
    renameSync(devices, archive);
    // Missing files are not exit evidence. Even with no live fixture processes, normal cleanup must fail closed.
    expect(await makeDaemon().start()).toMatchObject({ mode: "cleanup_only", verified: false });
    expect(await inspect()).toMatchObject({ canProceed: false, reason: "profile_scope_unverified" });
    const snapshot = daemon.locks.readDesiredState();
    expect(snapshot).toMatchObject({ targetStopState: "revoked", pendingCleanup: [], scopeKey: null });
    expect(snapshot.unverifiedTargets.every(item => item.reason === UNSCOPED_STOP_LEDGER_REASON)).toBe(true);
    // Simulate the existing operator-only completion protocol after independent offline verification.
    const lock = await daemon.locks.acquireRuntimeLock();
    try {
      expect(await daemon.locks.recordCleanupProgress(lock, snapshot.commandSeq - 1, { phase: "verified" }))
        .toMatchObject({ superseded: true });
      expect(daemon.locks.readDesiredState()).toEqual(snapshot);
      expect(await daemon.locks.recordCleanupProgress(lock, snapshot.commandSeq, { phase: "verified", reason: "fixture_offline_exit_verified" }))
        .toMatchObject({ superseded: false, ledger: { desiredState: "revoked" } });
    } finally { lock.release(); }
    expect(await inspect()).toMatchObject({ canProceed: true });
    for (const name of ["first", "second"]) expect(readFileSync(path.join(archive, name, "node", "cli-agents.db"), "utf8")).toBe(name);
  });

  it("distinguishes network_offline, device_revoked, and credential_superseded and runs unified CLI stop on revocation (S2.06 / S2.36)", async () => {
    const profileDir = makeTempDir("nex-revocation-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const createdNodes: Array<ReturnType<typeof makeTestDeviceNode>> = [];

    let bindingMode: "bound" | "offline" | "revoked" | "superseded" = "bound";
    const sessionByToken: Record<string, { sessionId: string; coreId: string }> = {
      "tok-v1": { sessionId: "sess-1", coreId: "core-1" },
      "tok-v2": { sessionId: "sess-2", coreId: "core-1" },
    };
    const request: CoreRequestFn = async (_origin, route, body) => {
      if (route === "/api/session") {
        const tok = String((body as { token?: string } | undefined)?.token ?? "");
        const match = sessionByToken[tok];
        if (!match) return { authenticated: false };
        return { authenticated: true, sessionId: match.sessionId, coreId: match.coreId, expiresAt: Date.now() + 7_200_000 };
      }
      if (route === "/api/state") {
        return {
          sync: { coreId: "ws-1" },
          devices:
            bindingMode === "revoked"
              ? []
              : [{ id: "dev-1", status: "bound", credential_id: bindingMode === "superseded" ? "cred-2" : "cred-1" }],
        };
      }
      if (route === "/api/devices") {
        return { deviceId: "dev-1", token: "dev-tok-1", credentialId: "cred-1" };
      }
      if (route.startsWith("/api/devices/binding")) {
        if (bindingMode === "offline") throw new Error("fetch failed: ECONNREFUSED");
        if (bindingMode === "revoked") return { deviceId: "dev-1", status: "revoked", credentialId: null };
        if (bindingMode === "superseded") return { deviceId: "dev-1", status: "bound", credentialId: "cred-2" };
        return { deviceId: "dev-1", status: "bound", credentialId: "cred-1" };
      }
      return { ok: true };
    };

    const endpoint = makeTestIpcEndpoint(profileDir, "rev");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request,
      createNode: () => {
        const node = makeTestDeviceNode();
        createdNodes.push(node);
        return node;
      },
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => ({
            stopped: [],
            alreadyExited: [],
            skipped: [],
            failed: [],
            unverified: [],
            hcListStatus: "verified" as const,
            runtimesStatus: "verified" as const,
          }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());

    await daemon.start();
    const revokedEvents: unknown[] = [];
    const clientWithEvents = new DaemonIpcClient({
      endpoint,
      platform: "linux",
      onEvent: (ev, payload) => {
        if (ev === "deviceRevoked") revokedEvents.push(payload);
      },
    });
    cleanups.push(() => clientWithEvents.close());
    await clientWithEvents.connect();
    await clientWithEvents.call("subscribe");
    await clientWithEvents.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: {
        origin: "https://core.example.com",
        name: "Test PC",
        token: "tok-v1",
        coreId: "core-1",
        sessionId: "sess-1",
        expiresAt: Date.now() + 7_200_000,
      },
    });

    await waitUntil(async () => {
      const st = (await clientWithEvents.call("get_state")) as { deviceId?: string; connected?: boolean };
      return st.deviceId === "dev-1" && st.connected === true;
    }, 3_000, "initial dev-1 connect");

    // 1. Network offline: MUST NOT revoke or invalidate session!
    bindingMode = "offline";
    expect(await daemon.checkDeviceBinding()).toMatchObject({ status: "network_offline" });
    expect(daemon.getSessionSnapshot().state).toBe("active");

    // 2. Superseded credentialId: MUST stop owned CLI (S2.06!) without invalidating login!
    bindingMode = "superseded";
    expect(await daemon.checkDeviceBinding()).toMatchObject({ status: "credential_superseded" });
    expect(daemon.getSessionSnapshot().state).toBe("active");
    expect(createdNodes[0]?.shutdownCalls.some((c) => c.stopOwnedCli === true)).toBe(true);
    await waitUntil(() => revokedEvents.length >= 1, 2_000, "deviceRevoked IPC event");

    // 3. Re-login cleanly (`sess-2`) with exact `expectedCommandSeq` to verify `device_revoked` triggers unified CLI stop without logging out!
    bindingMode = "bound";
    const seqAfterSupersede = ((await clientWithEvents.call("get_state")) as { commandSeq: number }).commandSeq;
    await clientWithEvents.call("set_session", {
      interactive: true,
      isNewLogin: true,
      expectedCommandSeq: seqAfterSupersede,
      session: {
        origin: "https://core.example.com",
        name: "Test PC",
        token: "tok-v2",
        coreId: "core-1",
        sessionId: "sess-2",
        expiresAt: Date.now() + 7_200_000,
      },
    });
    await waitUntil(async () => {
      const st = (await clientWithEvents.call("get_state")) as { connected?: boolean; deviceId?: string };
      return st.deviceId === "dev-1" && st.connected === true && createdNodes.length >= 2;
    }, 3_000, "second login connect");

    bindingMode = "revoked";
    expect(await daemon.checkDeviceBinding()).toMatchObject({ status: "device_revoked" });
    expect(daemon.getSessionSnapshot().state).toBe("active");
    expect(createdNodes[1]?.shutdownCalls.some((c) => c.stopOwnedCli === true)).toBe(true);
  });

  it("transitions to session_invalidated on 401 during running binding check without affecting device binding (S2.36)", async () => {
    const profileDir = makeTempDir("nex-s236-401-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let sessionRevoked = false;
    let bindingChecks = 0;

    const endpoint = makeTestIpcEndpoint(profileDir, "s236");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          if (sessionRevoked) throw Object.assign(new Error("Unauthorized"), { status: 401 });
          return { authenticated: true, sessionId: "sess-401", coreId: "core-1", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") {
          return { sync: { coreId: "ws-401" }, devices: [{ id: "dev-401", status: "bound", credential_id: "cred-401" }] };
        }
        if (route === "/api/devices") {
          return { deviceId: "dev-401", token: "dt-401", credentialId: "cred-401" };
        }
        if (route.startsWith("/api/devices/binding")) {
          bindingChecks += 1;
          if (sessionRevoked) throw Object.assign(new Error("Unauthorized"), { status: 401 });
          return { deviceId: "dev-401", status: "bound", credentialId: "cred-401" };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());

    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: {
        origin: "https://core.example.com",
        name: "Test PC",
        token: "tok-401",
        coreId: "core-1",
        sessionId: "sess-401",
        expiresAt: Date.now() + 7_200_000,
      },
    });
    await waitUntil(async () => {
      const st = (await cli.call("get_state")) as { deviceId?: string; connected?: boolean };
      return st.deviceId === "dev-401" && st.connected === true;
    }, 3_000, "dev-401 bound before session_401");

    sessionRevoked = true;
    expect(await daemon.checkDeviceBinding()).toMatchObject({ status: "session_invalidated" });
    expect(bindingChecks).toBe(1);
    expect(daemon.getSessionSnapshot().state).toBe("invalidated");
  });

  it("rotates tokens solely in Daemon, answers check_session_auth with use_newer_token, and ignores stale set_session", async () => {
    const profileDir = makeTempDir("nex-r05-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const nowBase = 1_700_000_000_000;
    let fakeNow = nowBase;

    const request: CoreRequestFn = async (_origin, route) => {
      if (route === "/api/auth/refresh") {
        return {
          token: "tok-v2-rotated",
          coreId: "core-1",
          sessionId: "sess-1",
          expiresAt: fakeNow + 3 * 3_600_000,
        };
      }
      if (route === "/api/session") {
        return { authenticated: true, sessionId: "sess-1", coreId: "core-1", expiresAt: fakeNow + 3 * 3_600_000 };
      }
      if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
      if (route === "/api/devices") return { deviceId: "dev-1", token: "dev-tok", credentialId: "cred-1" };
      return { ok: true };
    };

    const endpoint = makeTestIpcEndpoint(profileDir, "r05");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request,
      createNode: () => makeTestDeviceNode(),
      now: () => fakeNow,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());

    await daemon.start();
    const pushed: Array<{ loginGeneration?: number; tokenVersion?: number; token?: string }> = [];
    const cli = new DaemonIpcClient({
      endpoint,
      platform: "linux",
      onEvent: (ev, payload) => {
        if (ev === "sessionChanged" && payload && typeof payload === "object") {
          pushed.push(payload as { loginGeneration?: number; tokenVersion?: number; token?: string });
        }
      },
    });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("subscribe");

    // Set initial session expiring in 10 minutes (within 30m refresh lead window).
    await cli.call("set_session", {
      interactive: true,
      session: {
        origin: "https://core.example.com",
        name: "My PC",
        token: "tok-v1",
        coreId: "core-1",
        sessionId: "sess-1",
        expiresAt: fakeNow + 10 * 60_000,
      },
    });

    await daemon.refreshSessionIfNeeded();
    const after = daemon.getSessionSnapshot();
    expect(after.loginGeneration).toBe(1);
    expect(after.tokenVersion).toBe(2);
    expect(after.token).toBe("tok-v2-rotated");
    await waitUntil(
      () => pushed.some((p) => p.tokenVersion === 2 && p.token === "tok-v2-rotated"),
      2_000,
      "sessionChanged v2 push",
    );

    // GUI reporting a 401 from tokenVersion=1 gets `use_newer_token` instead of logging out!
    const authCheck = (await cli.call("check_session_auth", { loginGeneration: 1, tokenVersion: 1 })) as {
      action: string;
      session?: { tokenVersion: number; token: string };
    };
    expect(authCheck.action).toBe("use_newer_token");
    expect(authCheck.session?.tokenVersion).toBe(2);
    expect(authCheck.session?.token).toBe("tok-v2-rotated");

    // Reattaching GUI pushing a stale older token for the same session MUST NOT clobber rotated tok-v2!
    const stalePush = (await cli.call("set_session", {
      interactive: true,
      session: {
        origin: "https://core.example.com",
        name: "My PC",
        token: "tok-v1",
        coreId: "core-1",
        sessionId: "sess-1",
        expiresAt: fakeNow + 10 * 60_000,
      },
    })) as { session: { token: string; tokenVersion: number } };
    expect(stalePush.session.token).toBe("tok-v2-rotated");
    expect(stalePush.session.tokenVersion).toBe(2);

    // Monotonic comparison helper rejects older versions.
    expect(isSessionVersionNewerOrEqual({ loginGeneration: 1, tokenVersion: 2 }, { loginGeneration: 1, tokenVersion: 1 })).toBe(true);
    expect(isSessionVersionNewerOrEqual({ loginGeneration: 1, tokenVersion: 1 }, { loginGeneration: 1, tokenVersion: 2 })).toBe(false);
    expect(isSessionVersionNewerOrEqual({ loginGeneration: 2, tokenVersion: 1 }, { loginGeneration: 1, tokenVersion: 9 })).toBe(true);
  });

  it.skipIf(process.platform === "win32")("accepts only the 0.2.99 swapped parent for read-only candidate readiness", async () => {
    const root = makeTempDir("nb-mac-");
    const handoffId = "c1000000-0000-4000-8000-000000000001";
    const installDir = path.join(root, "NexBot.app");
    const previousVersionPath = path.join(root, `.NexBot-update-${handoffId}.app`);
    const installedGui = path.join(installDir, "Contents/MacOS/NexBot");
    const candidate = {
      profileDir: path.join(root, "default"),
      appVersion: "0.2.101",
      nodePath: path.join(installDir, "Contents/Resources/Executor/node"),
      pid: 50068,
      createTime: "Mon Dec 21 14:51:50 2026",
      parentPid: 21388,
      parentCreateTime: "Mon Dec 21 09:45:15 2026",
    };
    const peer: PeerIdentity = {
      pid: candidate.parentPid, uid: process.getuid!(), signed: true, teamId: "TEAM",
      bundleId: "cn.nexorai.nexbot.mac", executablePath: path.join(previousVersionPath, "Contents/MacOS/NexBot"),
    };
    // The released GUI can send just the original install path for both roles.
    const policy: PeerAuthPolicy = {
      platform: "darwin", expectedUid: peer.uid, requireCodeSignature: true, expectedMacTeamId: "TEAM",
      allowedMacBundleIds: [peer.bundleId!], allowedGuiExecutables: [installedGui], allowedUpdaterExecutables: [installedGui],
      verifyMacHandoffProbe: (p) => matchesMacHandoffProbe(p, candidate),
    };
    const profile = {
      profileDir: candidate.profileDir, phase: "launching_candidate", wasActiveBeforeHandoff: true,
      candidateDaemonLaunchPending: false, candidateDaemonPid: candidate.pid, candidateDaemonCreateTime: candidate.createTime,
    };
    const journal = {
      version: 1, kind: "update_handoff", handoffId, phase: "verifying_candidates", stopIntent: false,
      installDir, previousVersionPath, authorizedCandidatePath: installDir, targetVersion: candidate.appVersion,
      coordinatorPid: peer.pid, coordinatorCreateTime: candidate.parentCreateTime, profiles: [profile],
    };
    const journalPath = path.join(root, "handoff", "handoff-journal.json");
    mkdirSync(path.dirname(journalPath), { mode: 0o700 });
    const publish = (patch: Record<string, unknown>) =>
      writeFileSync(journalPath, JSON.stringify({ ...journal, ...patch }), { mode: 0o600 });
    expect(authorizePeer(peer, policy).allowed).toBe(false);
    for (const patch of [
      { phase: "rolled_back" }, { kind: "headless_boot_reservation" }, { handoffId: "../other" },
      { coordinatorPid: 400 }, { coordinatorCreateTime: candidate.createTime }, { targetVersion: "0.2.99" },
      { previousVersionPath: installDir }, { installDir: "/other.app" }, { authorizedCandidatePath: previousVersionPath },
      ...[
        { candidateDaemonLaunchPending: true }, { candidateDaemonPid: 400 }, { candidateDaemonCreateTime: "stale" },
        { phase: "stop_preempted" }, { profileDir: path.join(root, "other") },
      ].map((change) => ({ profiles: [{ ...profile, ...change }] })),
    ]) {
      publish(patch);
      expect(authorizePeer(peer, policy).allowed).toBe(false);
    }
    publish({});
    for (const patch of [
      { uid: peer.uid! + 1 }, { pid: 400 }, { signed: false }, { teamId: "OTHER" }, { bundleId: "other" },
      { executablePath: path.join(root, ".NexBot-update-other.app/Contents/MacOS/NexBot") },
    ]) {
      expect(authorizePeer({ ...peer, ...patch }, policy).allowed).toBe(false);
    }
    expect(authorizePeer(peer, policy)).toMatchObject({ tier: "update_coordinator", probeOnly: true });
    expect(authorizePeer({ ...peer, executablePath: installedGui }, policy).tier).toBe("gui_trusted");

    const endpoint = makeTestIpcEndpoint(root, "p");
    const server = new DaemonIpcServer({
      endpoint, policy, inspectSocketPeer: () => peer,
      onRequest: (_conn, op) => op === "ping" ? { ok: true } : { localReady: true },
    });
    cleanups.push(() => server.close());
    await server.start();
    const client = new DaemonIpcClient({ endpoint, platform: "darwin", narrowRole: "update_coordinator" });
    cleanups.push(() => client.close());
    await client.connect();
    await expect(client.call("ping")).resolves.toEqual({ ok: true });
    await expect(client.call("handoff_status")).resolves.toEqual({ localReady: true });
    for (const op of ["get_session_snapshot", "enter_draining", "cancel_draining", "prepare_handoff"] as const) {
      await expect(client.call(op)).rejects.toThrow(/not authorized/i);
    }
    await expect(client.call("narrow_role", { role: "gui_trusted" })).rejects.toThrow(/cannot narrow/i);
    publish({ phase: "committed" });
    await expect(client.call("handoff_status")).rejects.toThrow(/not authorized/i);
    publish({});
    renameSync(journalPath, journalPath + ".old");
    symlinkSync(journalPath + ".old", journalPath);
    expect(authorizePeer(peer, policy).allowed).toBe(false);
  });

  it("enforces 4-tier OS peer authorization, downward-only role narrowing, and <=100-byte Unix socket safety (R11)", async () => {
    const prodWinPolicy: PeerAuthPolicy = {
      platform: "win32",
      expectedSid: "S-1-5-21-1001",
      requireCodeSignature: true,
      allowedGuiExecutables: ["C:\\Program Files\\NexBot\\NexBot Client.exe"],
      allowedUpdaterExecutables: ["C:\\Program Files\\NexBot\\Updater.exe"],
      allowedUninstallerExecutables: ["C:\\Program Files\\NexBot\\Uninstall NexBot Client.exe"],
      allowSameUserPublicState: true,
    };

    // Cross-user SID MUST be rejected.
    expect(
      authorizePeer(
        { pid: 400, sid: "S-1-5-21-9999", executablePath: "C:\\Program Files\\NexBot\\NexBot Client.exe", authenticodeVerified: true },
        prodWinPolicy,
      ),
    ).toMatchObject({ allowed: false, reason: "user_sid_mismatch" });

    // Unsigned GUI in packaged prod mode MUST NOT get gui_trusted.
    expect(
      authorizePeer(
        { pid: 401, sid: "S-1-5-21-1001", executablePath: "C:\\Program Files\\NexBot\\NexBot Client.exe", authenticodeVerified: false },
        prodWinPolicy,
      ),
    ).toMatchObject({ tier: "public_state" });

    // Signed GUI gets gui_trusted.
    expect(
      authorizePeer(
        { pid: 402, sid: "S-1-5-21-1001", executablePath: "C:\\Program Files\\NexBot\\NexBot Client.exe", authenticodeVerified: true },
        prodWinPolicy,
      ),
    ).toMatchObject({ allowed: true, tier: "gui_trusted" });

    // Signed Uninstaller gets strictly uninstall_stop (cannot read credentials or mutate sessions, S2.28).
    const uninstUnsigned = authorizePeer(
      { pid: 403, sid: "S-1-5-21-1001", executablePath: "C:\\Program Files\\NexBot\\Uninstall NexBot Client.exe", authenticodeVerified: false },
      prodWinPolicy,
    );
    expect(uninstUnsigned.tier).not.toBe("uninstall_stop");
    const uninst = authorizePeer(
      { pid: 403, sid: "S-1-5-21-1001", executablePath: "C:\\Program Files\\NexBot\\Uninstall NexBot Client.exe", authenticodeVerified: true },
      prodWinPolicy,
    );
    expect(uninst).toMatchObject({ allowed: true, tier: "uninstall_stop" });
    expect(isOpAllowedForTier("uninstall_stop", uninst.tier)).toBe(true);
    expect(isOpAllowedForTier("get_session_snapshot", uninst.tier)).toBe(false);
    expect(isOpAllowedForTier("set_session", uninst.tier)).toBe(false);
    expect(isOpAllowedForTier("subscribe", uninst.tier)).toBe(false);

    // Downward-only narrowing rules:
    expect(canNarrowTier("gui_trusted", "uninstall_stop")).toBe(true);
    expect(canNarrowTier("uninstall_stop", "gui_trusted")).toBe(false);
    expect(canNarrowTier("public_state", "uninstall_stop")).toBe(false);

    // Live IPC server enforces narrow_role downward only and blocks escalation & credential reads!
    const tmp = makeTempDir("nex-ipc-tier-");
    const endpoint = makeTestIpcEndpoint(tmp, "tier");
    const server = new DaemonIpcServer({
      endpoint,
      policy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: (): PeerIdentity => ({ pid: process.pid, uid: 1000 }),
      onRequest: (_conn, op) => ({ op }),
    });
    cleanups.push(() => server.close());
    await server.start();

    const cli = new DaemonIpcClient({ endpoint, platform: "linux", narrowRole: "uninstall_stop" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await expect(cli.call("uninstall_stop")).resolves.toEqual({ op: "uninstall_stop" });
    await expect(cli.call("get_session_snapshot")).rejects.toThrow(/not authorized/i);
    await expect(cli.call("narrow_role", { role: "gui_trusted" })).rejects.toThrow(/Cannot narrow/i);

    // Unix socket path length <= 100 UTF-8 bytes on BOTH primary and fallback + symlink rejection:
    const longPrimary = path.join(tmp, "中".repeat(40));
    const shortFallback = makeTempDir("nb-");
    const resolved = resolveSafeUnixSocketPath({
      primaryDir: longPrimary,
      fallbackTmpDir: shortFallback,
      profileId: "profile-cjk-test",
    });
    expect(Buffer.byteLength(resolved, "utf8")).toBeLessThanOrEqual(MAX_UNIX_SOCKET_UTF8_BYTES);

    // When BOTH primary and fallback exceed 100 UTF-8 bytes, MUST throw!
    const hugeFallback = path.join(tmp, "a".repeat(95));
    expect(() =>
      resolveSafeUnixSocketPath({
        primaryDir: longPrimary,
        fallbackTmpDir: hugeFallback,
        profileId: "profile-too-long",
      }),
    ).toThrow(/100 UTF-8 bytes/i);

    // Symlinked socket directory MUST be rejected.
    const realTarget = path.join(tmp, "real-dir");
    mkdirSync(realTarget, { recursive: true });
    const linkDir = path.join(tmp, "link-dir");
    let symlinkCreated = false;
    try {
      symlinkSync(realTarget, linkDir, process.platform === "win32" ? "junction" : "dir");
      symlinkCreated = true;
    } catch (err) {
      const code = (err as NodeJS.ErrnoException)?.code;
      if (code !== "EPERM" && code !== "EACCES") throw err;
    }
    if (symlinkCreated) {
      expect(() =>
        resolveSafeUnixSocketPath({
          primaryDir: linkDir,
          fallbackTmpDir: shortFallback,
          profileId: "symlink-test",
        }),
      ).toThrow(/symlink/i);
    }
  });
});

describe("Stage 2: Bundle-anchored runtime manifest & $INSTDIR nesting guard (R02 / R11)", () => {
  it("verifies authentic staged runtime, rejects tampering, rejects writable-dir manifest, and refuses $INSTDIR nesting", () => {
    const base = makeTempDir("nex-manifest-");
    const installDir = path.join(base, "install");
    const sourceDir = path.join(installDir, "resources", "client-executor");
    mkdirSync(path.join(sourceDir, "client-node"), { recursive: true });
    writeFileSync(path.join(sourceDir, "node.exe"), "fake-node-binary");
    writeFileSync(path.join(sourceDir, "client-node", "desktop-daemon.js"), "console.log('ok');");

    const manifest = buildRuntimeManifest(sourceDir, { appVersion: "0.9.0", platform: "win32", arch: "x64" });
    const trustedManifestPath = path.join(sourceDir, RUNTIME_MANIFEST_FILENAME);
    writeFileSync(trustedManifestPath, JSON.stringify(manifest, null, 2));

    // Refuses staging inside or overlapping $INSTDIR (S2.37)!
    expect(() =>
      stageRuntimeAtomically({
        sourceDir,
        trustedManifestPath,
        stageBaseDir: path.join(installDir, "runtime-inside"),
        installDir,
        version: "0.9.0",
        requiredFiles: ["node.exe", "client-node/desktop-daemon.js"],
      }),
    ).toThrow(/inside or overlapping/i);

    // Stages cleanly outside $INSTDIR!
    const stageBaseDir = path.join(base, "localappdata", "runtime");
    const staged = stageRuntimeAtomically({
      sourceDir,
      trustedManifestPath,
      stageBaseDir,
      installDir,
      version: "0.9.0",
      requiredFiles: ["node.exe", "client-node/desktop-daemon.js"],
    });
    expect(staged.rootDigest).toBe(manifest.rootDigest);
    expect(existsSync(path.join(staged.stagedDir, "node.exe"))).toBe(true);

    // Rejects trusting a manifest placed INSIDE the writable staged directory!
    const forgedManifest = path.join(staged.stagedDir, RUNTIME_MANIFEST_FILENAME);
    writeFileSync(forgedManifest, JSON.stringify(manifest, null, 2));
    expect(
      verifyRuntimeDirectory({
        targetDir: staged.stagedDir,
        trustedManifestPath: forgedManifest,
        requireExternalTrustRoot: true,
      }),
    ).toMatchObject({ ok: false });

    // Rejects tampered file inside staged directory against bundle-anchored manifest!
    writeFileSync(path.join(staged.stagedDir, "node.exe"), "TAMPERED");
    expect(
      verifyRuntimeDirectory({
        targetDir: staged.stagedDir,
        trustedManifestPath,
        requireExternalTrustRoot: true,
      }),
    ).toMatchObject({ ok: false });
  });
});

describe("Stage 2: Lossless Windows DPAPI migration, quit choice & macOS in-executor TCC (P1-02 / §4.1 / §4.2)", () => {
  it("migrates legacy credentials/keys losslessly with read-only DB spot-check, skips expired logins, and aborts cleanly on DB mismatch", async () => {
    const profileDir = makeTempDir("nex-dpapi-mig-");
    const legacy = makeFakeLegacySafeStorage();
    const dpapi = makeRoundTripDpapiCodec();
    const wsDir = path.join(profileDir, "devices", "ws-abc");
    mkdirSync(wsDir, { recursive: true });

    const vaultKey = randomBytes(32);
    // Encrypt a real AES-256-GCM secret into device-secrets.db using vaultKey!
    const iv = randomBytes(12);
    const cipher = createCipheriv("aes-256-gcm", vaultKey, iv);
    const ciphertext = Buffer.concat([
      iv,
      cipher.update(JSON.stringify({ value: "s3cr3t" }), "utf8"),
      cipher.final(),
      cipher.getAuthTag(),
    ]).toString("base64");
    const db = new DatabaseSync(path.join(wsDir, "device-secrets.db"));
    db.exec("CREATE TABLE secrets (id TEXT PRIMARY KEY, ciphertext TEXT NOT NULL)");
    db.prepare("INSERT INTO secrets (id, ciphertext) VALUES (?, ?)").run("sec-1", ciphertext);
    db.close();

    // Seed legacy OSCrypt files (including an EXPIRED connection.bin that MUST NOT be revived!).
    const expiredConn = { origin: "https://core.example.com", token: "old-tok", coreId: "c1", sessionId: "s1", expiresAt: 1_000 };
    writeFileSync(path.join(profileDir, "connection.bin"), legacy.encryptString(JSON.stringify(expiredConn)));
    writeFileSync(path.join(profileDir, "devices", "consent-deadbeef.bin"), legacy.encryptString(JSON.stringify({ allowed: true })));
    writeFileSync(path.join(wsDir, "binding.bin"), legacy.encryptString(JSON.stringify({ deviceId: "d1", token: "dt1", cliAgents: true })));
    writeFileSync(path.join(wsDir, "key.bin"), legacy.encryptString(JSON.stringify(vaultKey.toString("base64"))));

    // 1. Run migration: consent, binding, and key migrate; expired connection.bin is skipped (NOT revived); DB spot-check passes!
    const first = await migrateWindowsProfileToDpapi({
      profileDir,
      legacySafeStorage: legacy,
      dpapi,
      now: () => 50_000,
    });
    expect(first.ok).toBe(true);
    expect(first.migratedCount).toBe(3);
    expect(first.skippedExpiredCount).toBe(1);
    expect(first.dbSpotChecks).toEqual([{ dbPath: path.join(wsDir, "device-secrets.db"), ok: true }]);
    expect(isDpapiEnvelope(readFileSync(path.join(profileDir, "connection.bin")))).toBe(false);
    expect(isDpapiEnvelope(readFileSync(path.join(wsDir, "binding.bin")))).toBe(true);
    expect(JSON.parse(unwrapDpapiEnvelope(readFileSync(path.join(wsDir, "key.bin")), dpapi))).toBe(vaultKey.toString("base64"));

    // 2. Re-entrant second run succeeds cleanly without mutating already-migrated files.
    const second = await migrateWindowsProfileToDpapi({
      profileDir,
      legacySafeStorage: legacy,
      dpapi,
      now: () => 50_000,
    });
    expect(second.ok).toBe(true);
    expect(second.alreadyMigratedCount).toBe(3);

    // 3. Corrupt device-secrets.db on a fresh profile -> migration MUST fail and leave legacy files untouched!
    const badProfile = makeTempDir("nex-dpapi-bad-");
    const badWs = path.join(badProfile, "devices", "ws-bad");
    mkdirSync(badWs, { recursive: true });
    const badDb = new DatabaseSync(path.join(badWs, "device-secrets.db"));
    badDb.exec("CREATE TABLE secrets (id TEXT PRIMARY KEY, ciphertext TEXT NOT NULL)");
    badDb.prepare("INSERT INTO secrets (id, ciphertext) VALUES (?, ?)").run("sec-1", Buffer.from("corrupted").toString("base64"));
    badDb.close();
    const rawLegacyKey = legacy.encryptString(JSON.stringify(randomBytes(32).toString("base64")));
    writeFileSync(path.join(badWs, "key.bin"), rawLegacyKey);

    const failed = await migrateWindowsProfileToDpapi({
      profileDir: badProfile,
      legacySafeStorage: legacy,
      dpapi,
    });
    expect(failed.ok).toBe(false);
    // Original legacy key.bin remains byte-for-byte intact!
    expect(readFileSync(path.join(badWs, "key.bin")).equals(rawLegacyKey)).toBe(true);
  });

  it("handles Windows quit dialog choices with zero side effects on cancel and degrades only device.computer on missing macOS TCC", async () => {
    expect(await promptWindowsQuitChoice({ hasActiveSessionOrDaemon: false, showDialog: async () => ({ response: 2 }) })).toBe("detach_only");
    expect(await promptWindowsQuitChoice({ hasActiveSessionOrDaemon: true, showDialog: async () => ({ response: 0 }) })).toBe("detach_only");
    expect(await promptWindowsQuitChoice({ hasActiveSessionOrDaemon: true, showDialog: async () => ({ response: 1 }) })).toBe("stop_all");
    expect(await promptWindowsQuitChoice({ hasActiveSessionOrDaemon: true, showDialog: async () => ({ response: 2 }) })).toBe("cancel");

    // macOS in-executor TCC check missing -> degrades ONLY device.computer while keeping exec & cliAgents online!
    const profileDir = makeTempDir("nex-mac-tcc-");
    const safeStorage = createDpapiSafeStorage(makeRoundTripDpapiCodec());
    const testNode = makeTestDeviceNode();
    const endpoint = makeTestIpcEndpoint(profileDir, "tcc");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      platform: "darwin",
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "darwin", expectedUid: 501, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 501 }),
      checkMacTcc: () => ({ accessibility: false, screenRecording: false, checkedInExecutor: true }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-mac", token: "dt-mac", credentialId: "cred-mac" };
        return { ok: true };
      },
      createNode: () => testNode,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());

    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "darwin" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      session: {
        origin: "https://core.example.com",
        name: "My Mac",
        token: "tok-1",
        coreId: "c1",
        sessionId: "s1",
        expiresAt: Date.now() + 3_600_000,
      },
    });
    let publicState: Record<string, unknown> = {};
    await waitUntil(async () => {
      publicState = (await cli.call("get_state")) as Record<string, unknown>;
      return publicState.deviceId === "dev-mac";
    }, 3_000, "dev-mac TCC bind");
    expect(publicState.deviceId).toBe("dev-mac");
    expect(publicState.exec).toBe(true);
    expect(publicState.computer).toBe(false);
    expect(publicState.tcc).toEqual({ accessibility: false, screenRecording: false, checkedInExecutor: true });
    expect((publicState.cliAgents as { enabled?: boolean })?.enabled).toBe(true);
    // Attempting to enable computer while executor TCC is denied MUST be rejected.
    await expect(cli.call("set_computer", { enabled: true })).rejects.toThrow(/辅助功能|录屏/);
  });
});

describe("Stage 2 Round 2 Regressions (S2.03–S2.41)", () => {
  it("never turns unverified live stop targets into cleanup_verified when superseded by higher seq or logout (S2.03)", async () => {
    const profileDir = makeTempDir("nex-s203-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let releaseFirstShutdown!: () => void;
    const shutdownStarted = new Promise<void>((resolve) => {
      // resolved inside shutdownBehavior
      releaseFirstShutdown = resolve;
    });
    let resolveStopGate!: () => void;
    const stopGate = new Promise<void>((resolve) => {
      resolveStopGate = resolve;
    });

    const slowUnverifiedNode = makeTestDeviceNode({
      shutdownBehavior: async () => {
        releaseFirstShutdown();
        await stopGate;
        return {
          verified: false,
          activeCallsAborted: 1,
          approvalsClosedGone: 0,
          cliCleanup: {
            stopped: [],
            failed: [],
            unverified: [{ launchId: "launch-stuck", address: "term-1", detail: "descendant still alive" }],
          },
          unverifiedCommands: [],
        };
      },
    });

    const revokeCalls: Array<Record<string, unknown>> = [];
    const endpoint = makeTestIpcEndpoint(profileDir, "s203");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route, body) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-1", token: "dt-1", credentialId: "cred-1" };
        if (route === "/api/devices/revoke") {
          revokeCalls.push((body ?? {}) as Record<string, unknown>);
          return { revoked: true };
        }
        return { ok: true };
      },
      createNode: () => slowUnverifiedNode,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());

    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-1", 3_000, "s203 bind");

    // Start first stop (seq=2), wait until shutdownAndCleanup is running, then supersede with logout (seq=3)!
    const stop1Promise = daemon.executeStopIntent("stopped_by_user", { reason: "first_stop" });
    await shutdownStarted;
    const stop2Promise = daemon.executeStopIntent("logged_out", { reason: "upgrade_logout", revoke: true });
    resolveStopGate();

    const [res1, res2] = await Promise.all([stop1Promise, stop2Promise]);
    expect(res1.verified).toBe(false);
    expect(res2.verified).toBe(false);
    expect(res2.stage).toBe("cleanup_partial_unknown");
    expect(res2.unverifiedTargets.some((t) => t.id === "launch-stuck")).toBe(true);
    // Upgraded logout MUST still revoke conditionally and clear session even while cleanup remains unverified!
    expect(revokeCalls.some((r) => r.expectedCredentialId === "cred-1")).toBe(true);
    expect(daemon.getSessionSnapshot().state).toBe("logged_out");
  });

  it("prevents late Account A pairing reply from hijacking Account B runtime on account switch (S2.04)", async () => {
    const profileDir = makeTempDir("nex-s204-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let releasePairA!: () => void;
    const pairAStarted = new Promise<void>((resolve) => { releasePairA = resolve; });
    let resolvePairAGate!: () => void;
    const pairAGate = new Promise<void>((resolve) => { resolvePairAGate = resolve; });
    const revokedIds: string[] = [];
    const configuredDevices: string[] = [];

    const endpoint = makeTestIpcEndpoint(profileDir, "s204");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route, body, token) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          if (tok === "tok-A") return { authenticated: true, sessionId: "sess-A", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
          if (tok === "tok-B") return { authenticated: true, sessionId: "sess-B", coreId: "core-B", expiresAt: Date.now() + 3_600_000 };
          return { authenticated: false };
        }
        if (route === "/api/state") {
          return { sync: { coreId: token === "tok-A" ? "ws-A" : "ws-B" }, devices: [] };
        }
        if (route === "/api/devices") {
          if (token === "tok-A") {
            releasePairA();
            await pairAGate;
            return { deviceId: "dev-A", token: "dt-A", credentialId: "cred-A" };
          }
          return { deviceId: "dev-B", token: "dt-B", credentialId: "cred-B" };
        }
        if (route === "/api/devices/revoke") {
          const credId = String((body as { expectedCredentialId?: string })?.expectedCredentialId ?? "");
          if (credId) revokedIds.push(credId);
          return { revoked: true };
        }
        return { ok: true };
      },
      createNode: () => {
        const n = makeTestDeviceNode();
        const origConfigure = n.node.configure.bind(n.node);
        n.node.configure = ((cfg: { deviceId?: string }) => {
          if (cfg.deviceId) configuredDevices.push(cfg.deviceId);
          origConfigure(cfg as never);
        }) as DeviceNode["configure"];
        return n;
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());

    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();

    // Start login A -> blocks inside `/api/devices` pairing.
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-A", coreId: "core-A", sessionId: "sess-A", expiresAt: Date.now() + 3_600_000 },
    });
    await pairAStarted;

    // Switch to Account B while A's pairing is still pending!
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-B", coreId: "core-B", sessionId: "sess-B", expiresAt: Date.now() + 3_600_000 },
    });
    // Now release A's late pairing reply.
    resolvePairAGate();

    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-B", 3_000, "dev-B active");
    expect(configuredDevices).toEqual(["dev-B"]);
    expect(revokedIds).toContain("cred-A");
  });

  it("verifies deviceToken in bindingStatus without leaking newer credentialId and retries legacy binding after transient network failure (R2.01 / S2.15)", async () => {
    // 1. Valid >=8-char machineId reuses the SAME deviceId with a NEW credentialId (R2.01)!
    const coreDir = makeTempDir("nex-s215-core-");
    const store = new CoreStore(coreDir, randomBytes(32), "test-core-token");
    cleanups.push(() => store.close());
    const gateway = new DeviceGateway(store, () => {});
    cleanups.push(() => gateway.close());
    const p1 = gateway.pair("PC", "sess-1", "windows", "machine-s215-stable");
    const p2 = gateway.pair("PC", "sess-1", "windows", "machine-s215-stable");
    expect(p2.deviceId).toBe(p1.deviceId);
    expect(p2.credentialId).not.toBe(p1.credentialId);
    expect(gateway.bindingStatus(p1.deviceId, { deviceToken: p1.token })).toMatchObject({
      status: "bound",
      tokenMatchesActive: false,
      credentialId: null,
    });
    expect(gateway.bindingStatus(p1.deviceId, { deviceToken: p2.token })).toMatchObject({
      status: "bound",
      tokenMatchesActive: true,
      credentialId: p2.credentialId,
    });

    // 2. Legacy binding without credentialId: transient network timeout MUST NOT freeze retries or re-pair (S2.15)!
    const profileDir = makeTempDir("nex-s215-net-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const { createHash } = await import("node:crypto");
    const wsHash = createHash("sha256").update(JSON.stringify(["https://core.example.com", "c1", "workspace", "ws-1"])).digest("hex");
    const wsFolder = path.join(profileDir, "devices", wsHash);
    mkdirSync(wsFolder, { recursive: true });
    writeFileSync(
      path.join(wsFolder, "binding.bin"),
      safeStorage.encryptString(JSON.stringify({
        deviceId: "dev-legacy-1",
        token: "legacy-dev-tok",
        origin: "https://core.example.com",
        sessionId: "s1",
        workspaceCoreId: "ws-1",
      })),
    );
    let bindingProofAttempts = 0;
    let pairCalls = 0;
    const endpoint = makeTestIpcEndpoint(profileDir, "s215-net");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [{ id: "dev-legacy-1", status: "bound", credential_id: "cred-backfilled" }] };
        if (route === "/api/devices") {
          pairCalls += 1;
          return { deviceId: "dev-unexpected", token: "bad", credentialId: "bad" };
        }
        if (route === "/api/devices/binding") {
          bindingProofAttempts += 1;
          if (bindingProofAttempts === 1) throw new Error("ETIMEDOUT");
          return { deviceId: "dev-legacy-1", status: "bound", tokenMatchesActive: true, credentialId: "cred-backfilled" };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 80,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => {
      const st = (await cli.call("get_state")) as { deviceId?: string; credentialId?: string };
      return st.deviceId === "dev-legacy-1" && st.credentialId === "cred-backfilled";
    }, 3_000, "legacy binding recovered on retry");
    expect(bindingProofAttempts).toBeGreaterThanOrEqual(2);
    expect(pairCalls).toBe(0);
  });

  it("retains runtime.lock on unverified DB close and waits for in-flight account-switch close before releasing (S2.08)", async () => {
    // 1. Failing DB close retains runtime.lock so second writer is rejected.
    const profileDir = makeTempDir("nex-s208-fail-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const failingCloseNode = makeTestDeviceNode({
      closeImpl: async () => {
        throw new Error("cli-agents.db close timed out");
      },
    });
    const endpoint = makeTestIpcEndpoint(profileDir, "s208");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-1", token: "dt-1", credentialId: "cred-1" };
        return { ok: true };
      },
      createNode: () => failingCloseNode,
      tickIntervalMs: 60_000,
    });
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-1", 3_000, "s208 bind");
    await daemon.releaseAndClose();
    const secondLocks = new ProfileLockManager(profileDir);
    await expect(secondLocks.acquireRuntimeLock()).rejects.toThrow(/already held/i);

    // 2. Slow account-switch close + concurrent releaseAndClose MUST keep runtime.lock until slow close completes (S2.08)!
    const switchDir = makeTempDir("nex-s208-switch-");
    const switchStorage = createAesKeySafeStorage(randomBytes(32));
    let closeStartedResolve!: () => void;
    const closeStarted = new Promise<void>((r) => { closeStartedResolve = r; });
    let releaseSlowClose!: () => void;
    const slowCloseGate = new Promise<void>((r) => { releaseSlowClose = r; });
    let nodeCount = 0;
    const switchEndpoint = makeTestIpcEndpoint(switchDir, "s208-sw");
    const swDaemon = new NexBotDesktopDaemon({
      profileDir: switchDir,
      safeStorage: switchStorage,
      ipcEndpoint: switchEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route, body) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          return { authenticated: true, sessionId: tok === "tok-B" ? "sB" : "sA", coreId: tok === "tok-B" ? "cB" : "cA", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") return { sync: { coreId: "ws-sw" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-sw", token: "dt-sw", credentialId: "cred-sw" };
        return { ok: true };
      },
      createNode: () => {
        nodeCount += 1;
        return makeTestDeviceNode(
          nodeCount === 1
            ? {
                closeImpl: async () => {
                  closeStartedResolve();
                  await slowCloseGate;
                },
              }
            : {},
        );
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => swDaemon.releaseAndClose());
    await swDaemon.start();
    const swCli = new DaemonIpcClient({ endpoint: switchEndpoint, platform: "linux" });
    cleanups.push(() => swCli.close());
    await swCli.connect();
    await swCli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-A", coreId: "cA", sessionId: "sA", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await swCli.call("get_state")) as { deviceId?: string }).deviceId === "dev-sw", 3_000, "s208 sw bind");

    // Start account switch (enters slow close of A's runtime), then immediately start concurrent releaseAndClose!
    const switchReq = swCli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-B", coreId: "cB", sessionId: "sB", expiresAt: Date.now() + 3_600_000 },
    }).catch(() => null);
    await closeStarted;
    let releaseFinished = false;
    const releasePromise = swDaemon.releaseAndClose().then(() => { releaseFinished = true; });
    await new Promise((r) => setTimeout(r, 40));
    expect(releaseFinished).toBe(false);
    // Second writer MUST be rejected while old runtime DB is still closing!
    await expect(new ProfileLockManager(switchDir).acquireRuntimeLock()).rejects.toThrow(/already held/i);
    releaseSlowClose();
    await Promise.allSettled([switchReq, releasePromise]);
    expect(releaseFinished).toBe(true);
  });

  it("verifies persisted node_calls with synthetic PID reuse (zero signals), missing computer identity, and strict binding_id scoping (R2.02 / S2.02 / S2.07)", async () => {
    const nodeDir = makeTempDir("nex-s207-");
    const db = new DatabaseSync(path.join(nodeDir, "node.db"));
    db.exec(`
      CREATE TABLE node_calls (
        binding_id TEXT NOT NULL,
        call_id TEXT NOT NULL,
        capability TEXT NOT NULL,
        status TEXT NOT NULL,
        process_identity_json TEXT,
        version INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (binding_id, call_id)
      );
    `);
    db.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "core-A:dev-A", "call-no-id", "device.exec", "running", null,
    );
    db.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "core-A:dev-A", "call-recycled", "device.exec", "running", JSON.stringify({ kind: "device_exec", pid: 424242, processCreateTime: "Mon Jan 1 00:00:00 1999" }),
    );
    db.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "core-A:dev-A", "call-comp-self", "device.computer", "running", JSON.stringify({ kind: "device_computer", pid: process.pid, processCreateTime: "Tue Dec 19 12:00:00 2026" }),
    );
    db.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "core-A:dev-A", "call-comp-noid", "device.computer", "running", JSON.stringify({ kind: "device_computer" }),
    );
    // Foreign binding B row in the SAME node.db MUST NEVER be mutated or signalled!
    db.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "core-B:dev-B", "call-foreign-B", "device.exec", "running", JSON.stringify({ kind: "device_exec", pid: 555555, processCreateTime: "Tue Dec 19 12:00:00 2026" }),
    );
    db.close();

    const signalsSent: Array<{ target: number; sig: string | number }> = [];
    const fakePosixTable = "424242 1 424242 Tue Dec 19 12:00:00 2026\n555555 1 555555 Tue Dec 19 12:00:00 2026\n";
    const res1 = await verifyAndCleanPersistedNodeCalls(nodeDir, {
      platform: "linux",
      expectedBinding: { coreId: "core-A", deviceId: "dev-A" },
      readCreateTime: async () => "Tue Dec 19 12:00:00 2026",
      run: async () => ({ code: 0, stdout: fakePosixTable, stderr: "" }),
      signal: (target, sig) => { signalsSent.push({ target, sig }); },
    });
    expect(res1.verified).toBe(false);
    // ZERO signals sent to recycled PID 424242 or foreign PID 555555!
    expect(signalsSent).toEqual([]);
    // Only call-no-id, call-comp-self, call-comp-noid remain unverified; call-recycled was verifiedExited!
    expect(res1.unverified.map((u) => u.id).sort()).toEqual(["call-comp-noid", "call-comp-self", "call-no-id"]);

    // Verify persisted DB state directly: call-recycled stamped verifiedExited; foreign binding B UNTOUCHED!
    const inspectDb = new DatabaseSync(path.join(nodeDir, "node.db"), { readOnly: true });
    try {
      const recycledRow = inspectDb
        .prepare("SELECT status, process_identity_json FROM node_calls WHERE binding_id=? AND call_id=?")
        .get("core-A:dev-A", "call-recycled") as { status: string; process_identity_json: string };
      expect(recycledRow.status).toBe("unknown");
      expect(JSON.parse(recycledRow.process_identity_json)).toEqual({ verifiedExited: true });
      const foreignRow = inspectDb
        .prepare("SELECT status, process_identity_json FROM node_calls WHERE binding_id=? AND call_id=?")
        .get("core-B:dev-B", "call-foreign-B") as { status: string; process_identity_json: string };
      expect(foreignRow.status).toBe("running");
    } finally {
      inspectDb.close();
    }

    // Surviving descendant AND unreadable process snapshot MUST keep rows unverified (NEVER mark verifiedExited, S2.07)!
    const aliveDir = makeTempDir("nex-s207-alive-");
    const aliveDb = new DatabaseSync(path.join(aliveDir, "node.db"));
    aliveDb.exec(`
      CREATE TABLE node_calls (
        binding_id TEXT NOT NULL,
        call_id TEXT NOT NULL,
        capability TEXT NOT NULL,
        status TEXT NOT NULL,
        process_identity_json TEXT,
        version INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (binding_id, call_id)
      );
    `);
    aliveDb.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "core-A:dev-A", "call-descendant-alive", "device.exec", "running", JSON.stringify({ kind: "device_exec", pid: 666666, processCreateTime: "Tue Dec 19 12:00:00 2026" }),
    );
    aliveDb.close();

    const aliveRes = await verifyAndCleanPersistedNodeCalls(aliveDir, {
      platform: "linux",
      expectedBinding: { coreId: "core-A", deviceId: "dev-A" },
      readCreateTime: async () => "Tue Dec 19 12:00:00 2026",
      // Root exited, descendant 666667 in same PGID/PPID stays alive!
      run: async () => ({ code: 0, stdout: "666667 666666 666666 Tue Dec 19 12:00:01 2026\n", stderr: "" }),
      signal: () => {},
    });
    expect(aliveRes.verified).toBe(false);
    expect(aliveRes.unverified.map((u) => u.id)).toContain("call-descendant-alive");

    const snapFailRes = await verifyAndCleanPersistedNodeCalls(aliveDir, {
      platform: "linux",
      expectedBinding: { coreId: "core-A", deviceId: "dev-A" },
      readCreateTime: async () => "Tue Dec 19 12:00:00 2026",
      run: async () => ({ code: 1, stdout: "", stderr: "ps failed" }),
      signal: () => {},
    });
    expect(snapFailRes.verified).toBe(false);
    expect(snapFailRes.unverified.map((u) => u.id)).toContain("call-descendant-alive");
    const checkAliveDb = new DatabaseSync(path.join(aliveDir, "node.db"), { readOnly: true });
    try {
      const row = checkAliveDb
        .prepare("SELECT process_identity_json FROM node_calls WHERE binding_id=? AND call_id=?")
        .get("core-A:dev-A", "call-descendant-alive") as { process_identity_json: string };
      expect(JSON.parse(row.process_identity_json).verifiedExited).not.toBe(true);
    } finally {
      checkAliveDb.close();
    }

    // `device.computer` when `readCreateTime` throws on a live PID (both self AND non-self PID) or `probePid` returns unknown MUST stay unverified (S2.07)!
    const compErrDir = makeTempDir("nex-s207-comperr-");
    const compErrDb = new DatabaseSync(path.join(compErrDir, "node.db"));
    compErrDb.exec(`
      CREATE TABLE node_calls (
        binding_id TEXT NOT NULL,
        call_id TEXT NOT NULL,
        capability TEXT NOT NULL,
        status TEXT NOT NULL,
        process_identity_json TEXT,
        version INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (binding_id, call_id)
      );
    `);
    const nonSelfPid = process.pid + 50_000;
    compErrDb.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "core-A:dev-A",
      "call-comp-readerr",
      "device.computer",
      "running",
      JSON.stringify({ kind: "device_computer", pid: process.pid, processCreateTime: "Tue Dec 19 12:00:00 2026" }),
    );
    compErrDb.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "core-A:dev-A",
      "call-comp-nonself-readerr",
      "device.computer",
      "running",
      JSON.stringify({ kind: "device_computer", pid: nonSelfPid, processCreateTime: "Tue Dec 19 12:00:00 2026" }),
    );
    compErrDb.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "core-A:dev-A",
      "call-comp-nonself-eperm",
      "device.computer",
      "running",
      JSON.stringify({ kind: "device_computer", pid: nonSelfPid + 1, processCreateTime: "Tue Dec 19 12:00:00 2026" }),
    );
    compErrDb.close();
    const compErrRes = await verifyAndCleanPersistedNodeCalls(compErrDir, {
      platform: "linux",
      expectedBinding: { coreId: "core-A", deviceId: "dev-A" },
      probePid: (pid) => (pid === nonSelfPid ? "alive" : "unknown"),
      readCreateTime: async () => { throw new Error("EPERM reading /proc"); },
    });
    expect(compErrRes.verified).toBe(false);
    expect(compErrRes.unverified.map((u) => u.id)).toContain("call-comp-readerr");
    expect(compErrRes.unverified.map((u) => u.id)).toContain("call-comp-nonself-readerr");
    expect(compErrRes.unverified.map((u) => u.id)).toContain("call-comp-nonself-eperm");
  });

  it("fails closed on corrupt desired-state.json (S2.10)", () => {
    const corruptProfile = makeTempDir("nex-s210-");
    mkdirSync(path.join(corruptProfile, "daemon"), { recursive: true });
    writeFileSync(path.join(corruptProfile, "daemon", "desired-state.json"), "{truncated json");
    const locks = new ProfileLockManager(corruptProfile);
    expect(() => locks.readDesiredState()).toThrow(DaemonLockError);
    expect(locks.tryReadDesiredState().ok).toBe(false);
  });

  it("redacts sensitive call arguments from gui_trusted and strips private fields from public_state (S2.29)", async () => {
    const redactionProfile = makeTempDir("nex-s229-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const endpoint = makeTestIpcEndpoint(redactionProfile, "s229");
    const nodeWithUnknown = makeTestDeviceNode({
      unknownCalls: [
        {
          call_id: "c-secret",
          capability: "device.exec",
          status: "unknown",
          received_at: 123,
          version: 1,
          arguments_json: '{"cmd":"echo SUPER_SECRET_TOKEN"}',
        },
      ],
    });
    const daemon = new NexBotDesktopDaemon({
      profileDir: redactionProfile,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-229", token: "dt-229", credentialId: "cred-229" };
        return { ok: true };
      },
      createNode: () => nodeWithUnknown,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();

    const guiCli = new DaemonIpcClient({ endpoint, platform: "linux" });
    const pubCli = new DaemonIpcClient({ endpoint, platform: "linux", narrowRole: "public_state" });
    cleanups.push(() => guiCli.close());
    cleanups.push(() => pubCli.close());
    await guiCli.connect();
    await pubCli.connect();
    await guiCli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await guiCli.call("get_state")) as { deviceId?: string }).deviceId === "dev-229", 3_000, "s229 bind");

    const guiState = (await guiCli.call("get_state")) as Record<string, unknown>;
    expect(JSON.stringify(guiState)).not.toContain("SUPER_SECRET_TOKEN");
    expect((guiState.unknownCalls as Array<Record<string, unknown>>)[0]?.call_id).toBe("c-secret");

    const pubState = (await pubCli.call("get_state")) as Record<string, unknown>;
    expect(pubState.unknownCalls).toBeUndefined();
    expect(pubState.root).toBeUndefined();
    expect(pubState.deviceId).toBeUndefined();
    expect(pubState.credentialId).toBeUndefined();
    expect(pubState.unknownCallCount).toBe(1);
    expect(JSON.stringify(pubState)).not.toContain("SUPER_SECRET_TOKEN");
  });

  it("rolls back all migrated files on partial .dpapi-swap- failure and aborts on missing key.bin or incomplete recovery journal (S2.31)", async () => {
    const profileDir = makeTempDir("nex-s231-rollback-");
    const legacy = makeFakeLegacySafeStorage();
    const dpapi = makeRoundTripDpapiCodec();
    const wsDir = path.join(profileDir, "devices", "ws-1");
    mkdirSync(wsDir, { recursive: true });

    const rawConsent = legacy.encryptString(JSON.stringify({ allowed: true }));
    const rawBinding = legacy.encryptString(JSON.stringify({ deviceId: "d1", token: "t1" }));
    writeFileSync(path.join(profileDir, "devices", "consent-abc.bin"), rawConsent);
    writeFileSync(path.join(wsDir, "binding.bin"), rawBinding);

    // Inject failure on the EXACT 2nd `.dpapi-swap-` rename and assert hit count === 2!
    let liveRenames = 0;
    const failedSwap = await migrateWindowsProfileToDpapi({
      profileDir,
      legacySafeStorage: legacy,
      dpapi,
      renameImpl: (src, dst) => {
        if (String(src).includes(".dpapi-swap-")) {
          liveRenames += 1;
          if (liveRenames === 2) throw new Error("simulated EACCES on second rename");
        }
        renameSync(src, dst);
      },
    });
    expect(liveRenames).toBe(2);
    expect(failedSwap.ok).toBe(false);
    expect(readFileSync(path.join(profileDir, "devices", "consent-abc.bin")).equals(rawConsent)).toBe(true);
    expect(readFileSync(path.join(wsDir, "binding.bin")).equals(rawBinding)).toBe(true);

    // Existing device-secrets.db WITHOUT key.bin MUST fail with exact error!
    const missingKeyProfile = makeTempDir("nex-s231-nokey-");
    const missingKeyWs = path.join(missingKeyProfile, "devices", "ws-nokey");
    mkdirSync(missingKeyWs, { recursive: true });
    writeFileSync(path.join(missingKeyWs, "device-secrets.db"), "sqlite-placeholder");
    const noKeyRes = await migrateWindowsProfileToDpapi({
      profileDir: missingKeyProfile,
      legacySafeStorage: legacy,
      dpapi,
    });
    expect(noKeyRes.ok).toBe(false);
    expect(noKeyRes.dbSpotChecks.some((c) => !c.ok && c.error === "device-secrets.db exists without key.bin")).toBe(true);

    // Interrupted recovery journal with a missing backup file MUST abort migration & preserve journal/backup dir!
    const brokenJournalProfile = makeTempDir("nex-s231-journal-");
    const jDaemonDir = path.join(brokenJournalProfile, "daemon");
    const jBackupDir = path.join(jDaemonDir, ".dpapi-backup-1");
    mkdirSync(jBackupDir, { recursive: true });
    const jPath = path.join(jDaemonDir, "dpapi-migration-journal.json");
    writeFileSync(
      jPath,
      JSON.stringify({
        version: 1,
        backupDir: jBackupDir,
        entries: [{ targetPath: path.join(brokenJournalProfile, "connection.bin"), backupPath: path.join(jBackupDir, "missing.orig") }],
      }),
    );
    const brokenRes = await migrateWindowsProfileToDpapi({
      profileDir: brokenJournalProfile,
      legacySafeStorage: legacy,
      dpapi,
    });
    expect(brokenRes.ok).toBe(false);
    expect(existsSync(jPath)).toBe(true);
    expect(existsSync(jBackupDir)).toBe(true);

    // Crash between backup deletion and journal deletion: a `"recovered"` journal converges cleanly on next run (S2.31)!
    const settledProfile = makeTempDir("nex-s231-settled-");
    const sDaemonDir = path.join(settledProfile, "daemon");
    mkdirSync(sDaemonDir, { recursive: true });
    const sJournalPath = path.join(sDaemonDir, "dpapi-migration-journal.json");
    writeFileSync(
      sJournalPath,
      JSON.stringify({
        version: 1,
        status: "recovered",
        backupDir: path.join(sDaemonDir, ".dpapi-backup-gone"),
        entries: [{ targetPath: path.join(settledProfile, "connection.bin"), backupPath: path.join(sDaemonDir, ".dpapi-backup-gone", "c.orig") }],
      }),
    );
    const settledRes = await migrateWindowsProfileToDpapi({
      profileDir: settledProfile,
      legacySafeStorage: legacy,
      dpapi,
    });
    expect(settledRes.ok).toBe(true);
    expect(existsSync(sJournalPath)).toBe(false);
  });

  it("verifies quit coordinator (cancel, immediate UI hide + async stop_all, unverified warning without blocking, detach_only) and second-controller reconnect preserving live work (S2.18 / S2.41)", async () => {
    let detached = 0;
    let quitCalls = 0;
    let stopCalls = 0;
    let unverifiedNotices = 0;
    const beginChoices: Array<"detach_only" | "stop_all"> = [];
    let nextDialogResponse = 2; // Cancel
    let nextStopVerified = false;
    let holdStopGate: Promise<void> | null = null;
    const coordinator = createWindowsQuitCoordinator({
      hasActiveSessionOrDaemon: () => true,
      showDialog: async () => ({ response: nextDialogResponse }),
      onBeginQuit: (choice) => { beginChoices.push(choice); },
      stopAllAndVerify: async () => {
        stopCalls += 1;
        if (holdStopGate) await holdStopGate;
        return { verified: nextStopVerified, error: nextStopVerified ? undefined : "still running" };
      },
      onStopUnverified: () => { unverifiedNotices += 1; },
      detachOnly: () => { detached += 1; },
      quitApp: () => { quitCalls += 1; },
    });

    // Cancel -> ZERO side effects!
    expect(await coordinator()).toEqual({ action: "cancel" });
    expect({ detached, quitCalls, stopCalls, unverifiedNotices, beginChoices }).toEqual({
      detached: 0, quitCalls: 0, stopCalls: 0, unverifiedNotices: 0, beginChoices: [],
    });

    // stop_all failing verification -> hides UI immediately, runs stop async, notifies warning, and still quits process cleanly without blocking modal!
    nextDialogResponse = 1;
    nextStopVerified = false;
    const unverifiedRes = await coordinator();
    expect(unverifiedRes.action).toBe("stop_all");
    expect(beginChoices).toEqual(["stop_all"]);
    await unverifiedRes.pending;
    expect({ detached, quitCalls, stopCalls, unverifiedNotices }).toEqual({
      detached: 0, quitCalls: 1, stopCalls: 1, unverifiedNotices: 1,
    });

    // stop_all succeeding -> hides UI immediately and returns BEFORE stopAllAndVerify finishes, does NOT exit process until async stop completes!
    let releaseStop!: () => void;
    holdStopGate = new Promise<void>((r) => { releaseStop = r; });
    nextDialogResponse = 1;
    nextStopVerified = true;
    const stopAllRes = await coordinator();
    expect(stopAllRes.action).toBe("stop_all");
    expect(beginChoices).toEqual(["stop_all", "stop_all"]);
    await new Promise((r) => setTimeout(r, 25));
    expect(quitCalls).toBe(1);
    // Duplicate quit while background stop is in flight is ignored.
    expect(await coordinator()).toEqual({ action: "ignored" });
    releaseStop();
    holdStopGate = null;
    await stopAllRes.pending;
    expect({ detached, quitCalls, stopCalls, unverifiedNotices }).toEqual({
      detached: 0, quitCalls: 2, stopCalls: 2, unverifiedNotices: 1,
    });

    // detach_only -> hides UI immediately, detaches ONLY, and quits!
    nextDialogResponse = 0;
    expect(await coordinator()).toEqual({ action: "detach_only" });
    expect(beginChoices).toEqual(["stop_all", "stop_all", "detach_only"]);
    expect({ detached, quitCalls }).toEqual({ detached: 1, quitCalls: 3 });

    // Live reconnect with a BRAND-NEW ClientDaemonController proves Daemon PID, commandSeq, session,
    // AND a live latch-blocked in-flight execution survive GUI disconnect with executions===1, zero abort, and single settlement (S2.41)!
    const profileDir = makeTempDir("nex-s241-reconn-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const daemonModule = await import("./desktop-daemon.ts");
    const testEndpoint = makeTestIpcEndpoint(profileDir, "s241");
    let nodeCreateCount = 0;
    let executions = 0;
    let aborted = false;
    let settled = 0;
    let activeCalls = 0;
    let releaseLiveCall!: () => void;
    const liveCallLatch = new Promise<void>((r) => { releaseLiveCall = r; });
    let liveCallPromise: Promise<void> | null = null;
    let triggerPublishState: (() => void) | null = null;
    const ctrl1 = new ClientDaemonController({
      daemonModule,
      profileDir,
      runtime: { runtimeDir: profileDir, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint: testEndpoint,
      inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }),
    });
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: testEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s-live", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-live" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-live", token: "dt-live", credentialId: "cred-live" };
        return { ok: true };
      },
      createNode: (_dir, _key, changed) => {
        nodeCreateCount += 1;
        triggerPublishState = changed;
        const base = makeTestDeviceNode();
        const fakeChild = {
          pid: 991234,
          exitCode: null as number | null,
          signalCode: null as NodeJS.Signals | null,
          kill: () => {
            aborted = true;
            return true;
          },
        } as unknown as ChildProcess;
        // Start a single live executing call blocked on `liveCallLatch` inside this node!
        executions += 1;
        activeCalls = 1;
        base.node.commands.add(fakeChild);
        liveCallPromise = liveCallLatch.then(() => {
          base.node.commands.delete(fakeChild);
          activeCalls = 0;
          settled += 1;
          triggerPublishState?.();
        });
        const origPublicState = base.node.publicState.bind(base.node);
        (base.node as { publicState: () => Record<string, unknown> }).publicState = () => ({
          ...origPublicState(),
          activeCalls,
        });
        const origClose = base.close.bind(base);
        return {
          ...base,
          close: async () => {
            if (activeCalls > 0) aborted = true;
            await origClose();
          },
        };
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => {
      releaseLiveCall?.();
      return daemon.releaseAndClose();
    });
    cleanups.push(() => ctrl1.detach());
    await daemon.start();

    expect(await ctrl1.ensureConnected({ spawnIfNeeded: false })).not.toBeNull();
    const attachResult = await ctrl1.setSession(
      { origin: "https://core.example.com", name: "PC", token: "tok-live", coreId: "c1", sessionId: "s-live", expiresAt: Date.now() + 3_600_000 },
      { interactive: true, isNewLogin: true },
    );
    expect(attachResult).toMatchObject({ accepted: true });
    await waitUntil(() => ctrl1.state()?.deviceId === "dev-live", 3_000, "s241 initial attach");
    const pidBefore = ctrl1.state()?.daemonPid;
    const seqBefore = ctrl1.state()?.commandSeq;
    expect(nodeCreateCount).toBe(1);
    expect(executions).toBe(1);
    expect(aborted).toBe(false);
    expect(settled).toBe(0);
    expect(ctrl1.state()?.activeCalls).toBe(1);
    expect((ctrl1.state()?.workload as { activeCommands?: number })?.activeCommands).toBe(1);

    // Detach GUI #1 completely, then attach a BRAND-NEW GUI controller #2 -> live call STILL running with ZERO abort/re-exec!
    ctrl1.detach();
    const ctrl2 = new ClientDaemonController({
      daemonModule,
      profileDir,
      runtime: { runtimeDir: profileDir, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint: testEndpoint,
      inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }),
    });
    cleanups.push(() => ctrl2.detach());
    expect(await ctrl2.ensureConnected({ spawnIfNeeded: false })).not.toBeNull();
    expect(ctrl2.state()?.daemonPid).toBe(pidBefore);
    expect(ctrl2.state()?.commandSeq).toBe(seqBefore);
    expect(ctrl2.sessionSnapshot()?.sessionId).toBe("s-live");
    expect(nodeCreateCount).toBe(1);
    expect(executions).toBe(1);
    expect(aborted).toBe(false);
    expect(settled).toBe(0);
    expect(ctrl2.state()?.activeCalls).toBe(1);
    expect((ctrl2.state()?.workload as { activeCommands?: number })?.activeCommands).toBe(1);

    // Release latch -> settles ONCE, zero abort, activeCalls drops to 0 on ctrl2!
    releaseLiveCall();
    await liveCallPromise;
    expect(executions).toBe(1);
    expect(aborted).toBe(false);
    expect(settled).toBe(1);
    await waitUntil(() => ctrl2.state()?.activeCalls === 0 && (ctrl2.state()?.workload as { activeCommands?: number })?.activeCommands === 0, 3_000, "s241 settled");
  });

  it("refuses already_stopped shortcut during uninstall when active ledger has dead runtime.lock (S2.23)", async () => {
    const daemonModule = await import("./desktop-daemon.ts");
    const crashProfile = makeTempDir("nex-s223-");
    mkdirSync(path.join(crashProfile, "devices", "ws-1", "node"), { recursive: true });
    const crashLocks = new ProfileLockManager(crashProfile);
    await crashLocks.submitResumeActive({ loginGeneration: 1, interactiveUserAction: true });
    const uninstallRes = await runUninstallStopHeadless({
      daemonModule,
      profileDir: crashProfile,
      runtime: { runtimeDir: crashProfile, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      timeoutMs: 350,
      platform: "linux",
    });
    expect(uninstallRes.stage).not.toBe("already_stopped");
    expect(uninstallRes.verified).toBe(false);
    expect(crashLocks.readDesiredState().desiredState).toBe("stopping");
  });

  it("retains unverified when target scope directory is missing (only foreign B exists) or pending target lacks scopeKey (S2.02)", async () => {
    const profileDir = makeTempDir("nex-s202-missing-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    // Only foreign Account B exists on disk
    const wsB = path.join(profileDir, "devices", "ws-only-b");
    const nodeB = path.join(wsB, "node");
    mkdirSync(nodeB, { recursive: true });
    writeFileSync(
      path.join(wsB, "binding.bin"),
      safeStorage.encryptString(JSON.stringify({
        deviceId: "dev-B",
        token: "tok-B",
        origin: "https://core.example.com",
        workspaceCoreId: "core-ws-B",
        credentialId: "cred-B",
      })),
    );
    const locks = new ProfileLockManager(profileDir);
    const stop = await locks.submitStopIntent({
      targetState: "stopped_by_user",
      scopeKey: "scope-account-A-missing",
      reason: "a_missing_only_b_present",
    });
    const rt = await locks.acquireRuntimeLock();
    await locks.recordCleanupProgress(rt, stop.ledger.commandSeq, {
      phase: "in_progress",
      pendingCleanup: [
        { kind: "herdr_terminal", id: "launch-A1", scopeKey: "scope-account-A-missing", launchId: "launch-A1" },
        { kind: "device_exec", id: "unscoped-cmd", pid: 424242, processCreateTime: "Mon Jan 1 00:00:00 2026" },
      ],
    });
    rt.release();

    let bStopCalls = 0;
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s202-miss"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => {
            bStopCalls += 1;
            return { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const };
          },
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
    });
    cleanups.push(() => daemon.releaseAndClose());
    const started = await daemon.start();
    expect(started.mode).toBe("cleanup_only");
    expect(started.verified).toBe(false);
    expect(bStopCalls).toBe(0);
    expect(started.ledger.unverifiedTargets.some((u) => u.id === "launch-A1")).toBe(true);
    expect(started.ledger.unverifiedTargets.some((u) => u.id === "unscoped-cmd")).toBe(true);

    // Sub-case B: crashed right after submitting stop intent (EMPTY pendingCleanup & EMPTY unverifiedTargets)
    // with known scopeKey A while ONLY foreign B exists on disk -> MUST still fail closed (`scope_unverifiable`, S2.02)!
    const emptyProfile = makeTempDir("nex-s202-empty-");
    const emptyWsB = path.join(emptyProfile, "devices", "ws-only-b");
    mkdirSync(path.join(emptyWsB, "node"), { recursive: true });
    writeFileSync(
      path.join(emptyWsB, "binding.bin"),
      safeStorage.encryptString(JSON.stringify({
        deviceId: "dev-B",
        token: "tok-B",
        origin: "https://core.example.com",
        workspaceCoreId: "core-ws-B",
        credentialId: "cred-B",
      })),
    );
    const emptyLocks = new ProfileLockManager(emptyProfile);
    const emptyStop = await emptyLocks.submitStopIntent({
      targetState: "stopped_by_user",
      scopeKey: "scope-account-A-missing-empty",
      reason: "crash_before_pending_list",
    });
    let emptyBStopCalls = 0;
    const emptyDaemon = new NexBotDesktopDaemon({
      profileDir: emptyProfile,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(emptyProfile, "s202-empty"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => {
            emptyBStopCalls += 1;
            return { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const };
          },
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
    });
    cleanups.push(() => emptyDaemon.releaseAndClose());
    const emptyStarted = await emptyDaemon.start();
    expect(emptyStarted.mode).toBe("cleanup_only");
    expect(emptyStarted.verified).toBe(false);
    expect(emptyBStopCalls).toBe(0);
    expect(emptyStarted.ledger.cleanupCompletedSeq).toBeLessThan(emptyStop.ledger.commandSeq);
    expect(emptyStarted.ledger.unverifiedTargets.some((u) => u.kind === "scope_unverifiable" && u.id === "scope-account-A-missing-empty")).toBe(true);

    // Sub-case C: Account A's `binding.bin` IS on disk, but its `node/` directory is missing/invisible while B is intact
    // and both ledger lists are empty -> MUST fail closed (`verified: false`, seq does NOT advance, ZERO operations on B, S2.02)!
    const noNodeProfile = makeTempDir("nex-s202-nonode-");
    const noNodeWsA = path.join(noNodeProfile, "devices", "ws-a-nonode");
    const noNodeWsB = path.join(noNodeProfile, "devices", "ws-b-intact");
    mkdirSync(noNodeWsA, { recursive: true });
    mkdirSync(path.join(noNodeWsB, "node"), { recursive: true });
    writeFileSync(
      path.join(noNodeWsA, "binding.bin"),
      safeStorage.encryptString(JSON.stringify({
        deviceId: "dev-A-nonode",
        token: "tok-A",
        origin: "https://core.example.com",
        workspaceCoreId: "core-ws-A",
        credentialId: "cred-A",
      })),
    );
    writeFileSync(
      path.join(noNodeWsB, "binding.bin"),
      safeStorage.encryptString(JSON.stringify({
        deviceId: "dev-B-intact",
        token: "tok-B",
        origin: "https://core.example.com",
        workspaceCoreId: "core-ws-B",
        credentialId: "cred-B",
      })),
    );
    const scopeA = deriveScopeKey(
      {
        osUser: currentOsUser(),
        profileDir: path.join(noNodeWsA, "node"),
        origin: "https://core.example.com",
        workspaceCoreId: "core-ws-A",
        deviceId: "dev-A-nonode",
      },
      "linux",
    ).scopeKey;
    const noNodeLocks = new ProfileLockManager(noNodeProfile);
    const noNodeStop = await noNodeLocks.submitStopIntent({
      targetState: "stopped_by_user",
      scopeKey: scopeA,
      reason: "a_binding_without_node_dir",
    });
    let noNodeBStops = 0;
    const noNodeDaemon = new NexBotDesktopDaemon({
      profileDir: noNodeProfile,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(noNodeProfile, "s202-nonode"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => {
            noNodeBStops += 1;
            return { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const };
          },
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
    });
    cleanups.push(() => noNodeDaemon.releaseAndClose());
    const noNodeStarted = await noNodeDaemon.start();
    expect(noNodeStarted.mode).toBe("cleanup_only");
    expect(noNodeStarted.verified).toBe(false);
    expect(noNodeBStops).toBe(0);
    expect(noNodeStarted.ledger.cleanupCompletedSeq).toBeLessThan(noNodeStop.ledger.commandSeq);
    expect(noNodeStarted.ledger.unverifiedTargets.some((u) => u.kind === "scope_unverifiable")).toBe(true);
    expect(existsSync(path.join(noNodeWsB, "binding.bin"))).toBe(true);
  });

  it("requires exact cli-agents.db launch_provenance exit proof across missing DB and restarted Daemon instances (S2.03)", async () => {
    const profileDir = makeTempDir("nex-s203-exact-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const { createHash } = await import("node:crypto");
    const wsHash = createHash("sha256").update(JSON.stringify(["https://core.example.com", "c1", "workspace", "ws-1"])).digest("hex");
    const wsFolder = path.join(profileDir, "devices", wsHash);
    const nodeDir = path.join(wsFolder, "node");
    const cliDbPath = path.join(nodeDir, "cli-agents.db");
    mkdirSync(nodeDir, { recursive: true });
    const expectedScopeKey = deriveScopeKey({
      osUser: currentOsUser(),
      profileDir: nodeDir,
      origin: "https://core.example.com",
      workspaceCoreId: "ws-1",
      deviceId: "dev-1",
    }, "linux").scopeKey;

    const writeCliDb = (endedAt: number | null) => {
      const db = new DatabaseSync(cliDbPath);
      try {
        db.exec(`
          CREATE TABLE IF NOT EXISTS launch_provenance (
            launch_id TEXT PRIMARY KEY,
            scope_key TEXT NOT NULL,
            origin_source TEXT NOT NULL,
            engine TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            ended_at INTEGER
          );
        `);
        db.prepare("INSERT OR REPLACE INTO launch_provenance (launch_id, scope_key, origin_source, engine, created_at, ended_at) VALUES (?, ?, 'launched', 'claude', 1000, ?)").run(
          "launch-3step",
          expectedScopeKey,
          endedAt,
        );
      } finally {
        db.close();
      }
    };
    writeCliDb(null);

    const makeCleanupBridgeStub = (stillAlive: boolean) => () =>
      ({
        setScope: () => {},
        stopAllOwned: async () => ({
          stopped: [],
          alreadyExited: [],
          skipped: [],
          failed: [],
          unverified: stillAlive ? [{ launchId: "launch-3step", address: "term-3step", detail: "still alive" }] : [],
          hcListStatus: "verified" as const,
          runtimesStatus: "verified" as const,
        }),
        detach: async () => {},
        waitForClosed: async () => true,
      }) as unknown as CliAgentBridge;

    const endpoint = makeTestIpcEndpoint(profileDir, "s203-3");
    const daemon1 = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-1", token: "dt-1", credentialId: "cred-1" };
        return { ok: true };
      },
      createNode: () =>
        makeTestDeviceNode({
          shutdownBehavior: async () => ({
            verified: false,
            activeCallsAborted: 0,
            approvalsClosedGone: 0,
            cliCleanup: {
              stopped: [],
              failed: [],
              unverified: [{ launchId: "launch-3step", address: "term-3step", detail: "descendant alive" }],
            },
            unverifiedCommands: [],
          }),
        }),
      createCleanupBridge: makeCleanupBridgeStub(true),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon1.releaseAndClose());
    await daemon1.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-1", 3_000, "s203-3 bind");

    // Step 1: initial stop records `launch-3step` as unverified.
    const r1 = await daemon1.executeStopIntent("stopped_by_user", { reason: "step1" });
    expect(r1.verified).toBe(false);
    expect(r1.unverifiedTargets.some((u) => u.id === "launch-3step")).toBe(true);
    await daemon1.releaseAndClose();

    // Step 2: DELETE `cli-agents.db` -> restarted Daemon with empty scan MUST STILL FAIL (`verified: false`)!
    unlinkSync(cliDbPath);
    const daemonMissingDb = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s203-nodb"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: makeCleanupBridgeStub(false),
    });
    const rMissing = await daemonMissingDb.start();
    expect(rMissing.mode).toBe("cleanup_only");
    expect(rMissing.verified).toBe(false);
    expect(rMissing.ledger.unverifiedTargets.some((u) => u.id === "launch-3step")).toBe(true);

    // Step 3: restore `cli-agents.db` with `ended_at = NULL` -> restarted Daemon MUST STILL FAIL!
    writeCliDb(null);
    const daemonStillOpen = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s203-open"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: makeCleanupBridgeStub(false),
    });
    const rOpen = await daemonStillOpen.start();
    expect(rOpen.mode).toBe("cleanup_only");
    expect(rOpen.verified).toBe(false);
    expect(rOpen.ledger.unverifiedTargets.some((u) => u.id === "launch-3step")).toBe(true);

    // Step 4: mark `launch-3step` `ended_at` in `cli-agents.db` -> restarted Daemon verifies exact exit and advances seq!
    writeCliDb(Date.now());
    const daemonVerified = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s203-done"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: makeCleanupBridgeStub(false),
    });
    const rDone = await daemonVerified.start();
    expect(rDone.mode).toBe("cleanup_only");
    expect(rDone.verified).toBe(true);
    expect(rDone.ledger.cleanupOutcome).toBe("verified");
    expect(rDone.ledger.cleanupCompletedSeq).toBe(rDone.ledger.commandSeq);

    // Sub-case B (first-stop anti-example): live `openOwnedProvenance()` lists launch `L-first-only`,
    // `cli-agents.db` lacks `L-first-only`, and `stopAllOwned()` returns empty -> MUST fail closed (`verified: false`)!
    const firstStopProfile = makeTempDir("nex-s203-first-");
    const firstWsHash = createHash("sha256").update(JSON.stringify(["https://core.example.com", "c1", "workspace", "ws-first"])).digest("hex");
    const firstNodeDir = path.join(firstStopProfile, "devices", firstWsHash, "node");
    const firstScope = deriveScopeKey(
      { osUser: currentOsUser(), profileDir: firstNodeDir, origin: "https://core.example.com", workspaceCoreId: "ws-first", deviceId: "dev-first" },
      "linux",
    ).scopeKey;
    const firstEndpoint = makeTestIpcEndpoint(firstStopProfile, "s203-first");
    const firstDaemon = new NexBotDesktopDaemon({
      profileDir: firstStopProfile,
      safeStorage,
      platform: "linux",
      ipcEndpoint: firstEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-first" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-first", token: "dt-first", credentialId: "cred-first" };
        return { ok: true };
      },
      createNode: () => {
        const tn = makeTestDeviceNode();
        (tn.node.bridge as unknown as { openOwnedProvenance: () => Array<{ launchId: string; scopeKey: string; engine: string; address: string | null; pid: number | null; processCreateTime: string | null }> }).openOwnedProvenance = () => [
          { launchId: "L-first-only", scopeKey: firstScope, engine: "claude", address: "term-first", pid: null, processCreateTime: null },
        ];
        (tn.node as { hasBoundBridgeForScope?: (s: string | null) => boolean }).hasBoundBridgeForScope = () => true;
        return tn;
      },
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => ({ stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => firstDaemon.releaseAndClose());
    await firstDaemon.start();
    const firstCli = new DaemonIpcClient({ endpoint: firstEndpoint, platform: "linux" });
    cleanups.push(() => firstCli.close());
    await firstCli.connect();
    await firstCli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await firstCli.call("get_state")) as { deviceId?: string }).deviceId === "dev-first", 3_000, "s203-first bind");
    const firstStopRes = await firstDaemon.executeStopIntent("stopped_by_user", { reason: "first_stop_missing_db" });
    expect(firstStopRes.verified).toBe(false);
    expect(firstStopRes.unverifiedTargets.some((u) => u.kind === "herdr_terminal" && u.id === "L-first-only")).toBe(true);
    expect(firstStopRes.ledger.cleanupCompletedSeq).toBeLessThan(firstStopRes.commandSeq);

    // Sub-case C (REAL CliAgentBridge, S2.03): prior `herdr_scope(scope-hc)` + `herdr_address` MUST stay
    // unverified when endpoint lock is occupied (so `getHc()` returns null on a fresh bridge with empty `cli-agents.db`),
    // and ONLY clear after the real `CliAgentBridge` actually lists HC (`hcListStatus === "verified"`)!
    const hcRecProfile = makeTempDir("nex-s203-hcrec-");
    const hcWsHash = createHash("sha256").update(JSON.stringify(["https://core.example.com", "c1", "workspace", "ws-hc"])).digest("hex");
    const hcNodeDir = path.join(hcRecProfile, "devices", hcWsHash, "node");
    const hcDerived = deriveScopeKey(
      { osUser: currentOsUser(), profileDir: hcNodeDir, origin: "https://core.example.com", workspaceCoreId: "ws-hc", deviceId: "dev-hc" },
      "linux",
    );
    const hcSocket = hcSocketPath({ hash: hcDerived.endpointHash, dataDir: hcNodeDir, platform: "linux", tmpdir: os.tmpdir() });
    let realHcListCalls = 0;
    const makeRealCleanupBridge = (dir: string) => {
      const fakeHc = new FakeHc();
      const origList = fakeHc.list.bind(fakeHc);
      fakeHc.list = async (filter) => {
        realHcListCalls += 1;
        return origList(filter);
      };
      return new CliAgentBridge({
        dir,
        platform: "linux",
        hc: () => fakeHc,
        housekeeping: false,
        sweepHerdrCores: false,
        claudeDirs: [path.join(dir, "fixture-claude")],
        codexHomes: [path.join(dir, "fixture-codex")],
        zcodeHomes: [path.join(dir, "fixture-zcode")],
        agyDir: path.join(dir, "fixture-agy"),
        homedir: path.join(dir, "fixture-home"),
        resolveCli: async () => null,
        systemProxy: async () => ({}),
      });
    };
    const hcRecEndpoint = makeTestIpcEndpoint(hcRecProfile, "s203-hcrec");
    const hcRecDaemon = new NexBotDesktopDaemon({
      profileDir: hcRecProfile,
      safeStorage,
      platform: "linux",
      ipcEndpoint: hcRecEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-hc" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-hc", token: "dt-hc", credentialId: "cred-hc" };
        return { ok: true };
      },
      createNode: () =>
        makeTestDeviceNode({
          shutdownBehavior: async () => ({
            verified: false,
            activeCallsAborted: 0,
            approvalsClosedGone: 0,
            cliCleanup: {
              stopped: [],
              failed: [{ address: "term-transient-addr", detail: "temporary hc disconnect" }],
              unverified: [{ launchId: "scope-hc", address: null, detail: "herdr-core unavailable during cleanup" }],
              hcListStatus: "unavailable",
              runtimesStatus: "verified",
            },
            unverifiedCommands: [],
          }),
        }),
      createCleanupBridge: (dir) => makeRealCleanupBridge(dir),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => hcRecDaemon.releaseAndClose());
    await hcRecDaemon.start();
    const hcRecCli = new DaemonIpcClient({ endpoint: hcRecEndpoint, platform: "linux" });
    cleanups.push(() => hcRecCli.close());
    await hcRecCli.connect();
    await hcRecCli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await hcRecCli.call("get_state")) as { deviceId?: string }).deviceId === "dev-hc", 3_000, "s203-hc bind");
    // Occupy the endpoint lock in `cli-agents.db` (ZERO open provenance rows!) so real `CliAgentBridge.getHc()` returns `null`!
    const lockHolderStore = new CliLocalStore(path.join(hcNodeDir, "cli-agents.db"));
    expect(lockHolderStore.tryAcquireEndpointLock(hcSocket, process.pid, "other-instance-lock-token", () => true)).toBe(true);
    lockHolderStore.close();

    const hcFailRes = await hcRecDaemon.executeStopIntent("stopped_by_user", { reason: "hc_transient_fail" });
    expect(hcFailRes.verified).toBe(false);
    expect(hcFailRes.unverifiedTargets.some((u) => u.kind === "herdr_scope" && u.id === "scope-hc")).toBe(true);
    expect(hcFailRes.unverifiedTargets.some((u) => u.kind === "herdr_address" && u.id === "term-transient-addr")).toBe(true);
    expect(realHcListCalls).toBe(0);
    await hcRecDaemon.releaseAndClose();

    // Restarted Daemon retry while endpoint lock is STILL held (fresh bridge, zero open provenance rows, `getHc()` -> null):
    // MUST preserve prior `herdr_scope` AND `herdr_address` as unverified and NEVER advance `cleanupCompletedSeq`!
    const hcStillBusyDaemon = new NexBotDesktopDaemon({
      profileDir: hcRecProfile,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(hcRecProfile, "s203-hcbusy"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: (dir) => makeRealCleanupBridge(dir),
    });
    cleanups.push(() => hcStillBusyDaemon.releaseAndClose());
    const hcBusyRes = await hcStillBusyDaemon.start();
    expect(hcBusyRes.mode).toBe("cleanup_only");
    expect(hcBusyRes.verified).toBe(false);
    expect(realHcListCalls).toBe(0);
    expect(hcBusyRes.ledger.cleanupCompletedSeq).toBeLessThan(hcBusyRes.ledger.commandSeq);
    expect(hcBusyRes.ledger.unverifiedTargets.some((u) => u.kind === "herdr_scope" && u.id === "scope-hc")).toBe(true);
    expect(hcBusyRes.ledger.unverifiedTargets.some((u) => u.kind === "herdr_address" && u.id === "term-transient-addr")).toBe(true);

    // Release endpoint lock -> real `CliAgentBridge` actually calls `hc.list(...)` (`hcListStatus === "verified"`):
    // now prior `herdr_scope` and `herdr_address` settle and `cleanupCompletedSeq` advances!
    const releaseStore = new CliLocalStore(path.join(hcNodeDir, "cli-agents.db"));
    releaseStore.releaseEndpointLock(hcSocket, process.pid, "other-instance-lock-token");
    releaseStore.close();
    const hcRecoveredDaemon = new NexBotDesktopDaemon({
      profileDir: hcRecProfile,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(hcRecProfile, "s203-hcok"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: (dir) => makeRealCleanupBridge(dir),
    });
    cleanups.push(() => hcRecoveredDaemon.releaseAndClose());
    const hcOkRes = await hcRecoveredDaemon.start();
    expect(hcOkRes.mode).toBe("cleanup_only");
    expect(hcOkRes.verified).toBe(true);
    expect(realHcListCalls).toBeGreaterThanOrEqual(1);
    expect(hcOkRes.ledger.cleanupOutcome).toBe("verified");
    expect(hcOkRes.ledger.cleanupCompletedSeq).toBe(hcOkRes.ledger.commandSeq);
    expect(hcOkRes.ledger.unverifiedTargets).toEqual([]);

    // Sub-case D (`scope-runtimes` settlement, S2.03): `scope-runtimes` maps to `kind: "runtime_scope"`
    // (NOT `herdr_terminal`) and settles ONLY when retry reports `runtimesStatus === "verified"`!
    const rtProfile = makeTempDir("nex-s203-runtimes-");
    let runtimesVerifiedNow = false;
    const rtEndpoint = makeTestIpcEndpoint(rtProfile, "s203-rt");
    const rtDaemon = new NexBotDesktopDaemon({
      profileDir: rtProfile,
      safeStorage,
      platform: "linux",
      ipcEndpoint: rtEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-rt" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-rt", token: "dt-rt", credentialId: "cred-rt" };
        return { ok: true };
      },
      createNode: () =>
        makeTestDeviceNode({
          shutdownBehavior: async () => ({
            verified: false,
            activeCallsAborted: 0,
            approvalsClosedGone: 0,
            cliCleanup: {
              stopped: [],
              failed: [],
              unverified: [{ launchId: "scope-runtimes", address: null, detail: "scope switched before closing AGY/ZCode" }],
              hcListStatus: "verified",
              runtimesStatus: "unverified",
            },
            unverifiedCommands: [],
          }),
        }),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () =>
            runtimesVerifiedNow
              ? { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "not_probed" as const, runtimesStatus: "verified" as const }
              : {
                  stopped: [],
                  alreadyExited: [],
                  skipped: [],
                  failed: [],
                  unverified: [{ launchId: "scope-runtimes", address: null, detail: "runtimes still unverified" }],
                  hcListStatus: "not_probed" as const,
                  runtimesStatus: "unverified" as const,
                },
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => rtDaemon.releaseAndClose());
    await rtDaemon.start();
    const rtCli = new DaemonIpcClient({ endpoint: rtEndpoint, platform: "linux" });
    cleanups.push(() => rtCli.close());
    await rtCli.connect();
    await rtCli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await rtCli.call("get_state")) as { deviceId?: string }).deviceId === "dev-rt", 3_000, "s203-rt bind");
    const rtFail = await rtDaemon.executeStopIntent("stopped_by_user", { reason: "rt_fail" });
    expect(rtFail.verified).toBe(false);
    expect(rtFail.unverifiedTargets.some((u) => u.kind === "runtime_scope" && u.id === "scope-runtimes")).toBe(true);
    expect(rtFail.unverifiedTargets.some((u) => u.kind === "herdr_terminal" && u.id === "scope-runtimes")).toBe(false);
    // Retry with `runtimesStatus === "verified"` settles `runtime_scope` cleanly without needing any `launch_provenance` row!
    runtimesVerifiedNow = true;
    const rtOk = await rtDaemon.executeStopIntent("stopped_by_user", { reason: "rt_recovered" });
    expect(rtOk.verified).toBe(true);
    expect(rtOk.ledger.cleanupOutcome).toBe("verified");
    expect(rtOk.ledger.cleanupCompletedSeq).toBe(rtOk.commandSeq);
    expect(rtOk.unverifiedTargets).toEqual([]);
  });

  it("verifies persisted CLI launches on revocation even after CLI was disabled on the node (S2.06)", async () => {
    const profileDir = makeTempDir("nex-s206-disabled-cli-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let persistedCleanupChecked = 0;
    const endpoint = makeTestIpcEndpoint(profileDir, "s206-dis");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-dis", token: "dt-dis", credentialId: "cred-dis" };
        if (route.startsWith("/api/devices/binding")) return { deviceId: "dev-dis", status: "revoked", credentialId: null };
        return { ok: true };
      },
      createNode: (dir) => {
        mkdirSync(path.join(dir, "node"), { recursive: true });
        const testNode = makeTestDeviceNode({
          shutdownBehavior: async () => ({
            verified: true,
            activeCallsAborted: 0,
            approvalsClosedGone: 0,
            cliCleanup: null, // CLI bridge was removed after user disabled CLI!
            unverifiedCommands: [],
          }),
        });
        (testNode.node as { bridge?: unknown }).bridge = undefined;
        return testNode;
      },
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => {
            persistedCleanupChecked += 1;
            return {
              stopped: [],
              alreadyExited: [],
              skipped: [],
              failed: [],
              unverified: [{ launchId: "surviving-after-cli-off", address: "term-off", detail: "descendant alive" }],
              hcListStatus: "verified" as const,
              runtimesStatus: "verified" as const,
            };
          },
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-dis", 3_000, "s206-dis bind");

    expect(await daemon.checkDeviceBinding()).toMatchObject({ status: "device_revoked" });
    expect(persistedCleanupChecked).toBeGreaterThanOrEqual(1);
    const ledger = daemon.locks.readDesiredState();
    expect(ledger.cleanupOutcome).toBe("partial_unknown");
    expect(ledger.unverifiedTargets.some((u) => u.id === "surviving-after-cli-off")).toBe(true);
  });

  it("normalizes mixed-case boot UUIDs / omitted Swift optionals and serializes concurrent same-PID reapers (S2.11 / S2.12)", async () => {
    // 1. S2.11 cross-language golden JSON: uppercase boot UUID & omitted processCreateTime MUST NOT mark live lock dead!
    const profileDir = makeTempDir("nex-s211-golden-");
    mkdirSync(path.join(profileDir, "daemon"), { recursive: true });
    const swiftLikeLock = {
      version: 1,
      purpose: "control",
      pid: process.pid,
      host: "test-mac.local",
      token: "11111111-1111-4111-8111-111111111111",
      createdAt: Date.now(),
      boot: "ABCDEF01-2345-4678-9ABC-DEF012345678",
      uptime: 1000,
    };
    writeFileSync(path.join(profileDir, "daemon", "control.lock"), `${JSON.stringify(swiftLikeLock)}\n`);
    const locks = new ProfileLockManager(profileDir, {
      platform: "darwin",
      hostname: () => "test-mac.local",
      bootSession: () => "abcdef01-2345-4678-9abc-def012345678",
      uptimeMs: () => 2000,
      isProcessAlive: (pid) => pid === process.pid,
      readProcessCreateTime: async () => "Tue Dec 19 12:00:00 2026",
    });
    await expect(locks.withControlLock(() => "hijacked", { timeoutMs: 60 })).rejects.toThrow(/already held|timeout/i);

    // 2. S2.12 concurrent same-PID reapers on a dead lock MUST serialize cleanly and NEVER delete a newly acquired lock!
    const raceDir = makeTempDir("nex-s212-race-");
    mkdirSync(path.join(raceDir, "daemon"), { recursive: true });
    const deadOwner = {
      version: 1,
      purpose: "control",
      pid: 999999,
      processCreateTime: null,
      host: "test-host",
      token: "22222222-2222-4222-8222-222222222222",
      createdAt: Date.now() - 10_000,
      boot: "boot-same",
      uptime: 500,
    };
    writeFileSync(path.join(raceDir, "daemon", "control.lock"), `${JSON.stringify(deadOwner)}\n`);
    const sharedEnv: LockEnvironment = {
      platform: "linux",
      hostname: () => "test-host",
      bootSession: () => "boot-same",
      uptimeMs: () => 2000,
      isProcessAlive: (pid) => pid === process.pid,
      readProcessCreateTime: async () => "Tue Dec 19 12:00:00 2026",
    };
    const mgrA = new ProfileLockManager(raceDir, sharedEnv);
    const mgrB = new ProfileLockManager(raceDir, sharedEnv);
    const order: string[] = [];
    await Promise.all([
      mgrA.withControlLock(async () => {
        order.push("A-enter");
        await new Promise((r) => setTimeout(r, 40));
        order.push("A-exit");
      }, { timeoutMs: 2_000 }),
      mgrB.withControlLock(async () => {
        order.push("B-enter");
        await new Promise((r) => setTimeout(r, 20));
        order.push("B-exit");
      }, { timeoutMs: 2_000 }),
    ]);
    // Strict mutual exclusion: A and B MUST NOT overlap!
    expect(order[0] === "A-enter" ? order : [order[2], order[3], order[0], order[1]]).toEqual(["A-enter", "A-exit", "B-enter", "B-exit"]);

    // 3. S2.12 holder release failure: 1st `withControlLock` body succeeds while `unlinkSync` fails once ->
    //    2nd sequential same-PID call recovers via exact finished owner token, while an active sibling STILL blocks!
    const relDir = makeTempDir("nex-s212-holder-rel-");
    let failUnlinkOnce = true;
    const relEnv: LockEnvironment = {
      platform: "linux",
      hostname: () => "test-host",
      bootSession: () => "boot-same",
      uptimeMs: () => 2000,
      isProcessAlive: (pid) => pid === process.pid,
      readProcessCreateTime: async () => "Tue Dec 19 12:00:00 2026",
      unlinkSync: (p) => {
        if (failUnlinkOnce && String(p).endsWith("control.lock")) {
          failUnlinkOnce = false;
          const e = new Error("simulated EACCES") as NodeJS.ErrnoException;
          e.code = "EACCES";
          throw e;
        }
        unlinkSync(p);
      },
    };
    const relMgr = new ProfileLockManager(relDir, relEnv);
    await expect(relMgr.withControlLock(() => "body-ran", { timeoutMs: 200 })).rejects.toThrow(/release control\.lock/i);
    // Next sequential same-PID call recovers cleanly via finished owner token!
    expect(await relMgr.withControlLock(() => "recovered-ok", { timeoutMs: 500 })).toBe("recovered-ok");
    // Meanwhile an ACTIVE sibling handle in the same PID MUST still block a second caller!
    await relMgr.withControlLock(async () => {
      await expect(relMgr.withControlLock(() => "should-block", { timeoutMs: 60 })).rejects.toThrow(/already held|timeout/i);
    }, { timeoutMs: 500 });
  });

  it("rejects stale expectedCommandSeq on set_session and preserves V2 when paused resume_active gets late 401 (S2.16)", async () => {
    const profileDir = makeTempDir("nex-s216-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let pauseResumeVerify = false;
    let resumeVerifyStartedResolve!: () => void;
    const resumeVerifyStarted = new Promise<void>((r) => { resumeVerifyStartedResolve = r; });
    let releaseResumeVerify!: () => void;
    const resumeVerifyGate = new Promise<void>((r) => { releaseResumeVerify = r; });

    let paired216 = false;
    const endpoint = makeTestIpcEndpoint(profileDir, "s216");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route, body) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          if (pauseResumeVerify && tok === "tok-v1") {
            resumeVerifyStartedResolve();
            await resumeVerifyGate;
            throw Object.assign(new Error("Unauthorized"), { status: 401 });
          }
          return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/auth/refresh") {
          return { token: "tok-v2", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") {
          return {
            sync: { coreId: "ws-1" },
            devices: paired216 ? [{ id: "dev-216", status: "bound", credential_id: "cred-216" }] : [],
          };
        }
        if (route === "/api/devices") {
          paired216 = true;
          return { deviceId: "dev-216", token: "dt-216", credentialId: "cred-216" };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();

    // 1. Seed V1, capture seq, advance stop seq -> stale expectedCommandSeq MUST be rejected (`stop_preempted`)!
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-v1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    const seq1 = ((await cli.call("get_state")) as { commandSeq: number }).commandSeq;
    await daemon.executeStopIntent("stopped_by_user", { reason: "interleaved_stop" });
    const rejected = (await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      expectedCommandSeq: seq1,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-late", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    })) as { accepted: boolean; reason?: string };
    expect(rejected.accepted).toBe(false);
    expect(rejected.reason).toBe("stop_preempted");

    // 1b. Omitting `expectedCommandSeq` while stopped MUST be rejected (`missing_expected_command_seq`, S2.16)!
    const missingSeqRes = (await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-noseq", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    })) as { accepted: boolean; reason?: string };
    expect(missingSeqRes.accepted).toBe(false);
    expect(missingSeqRes.reason).toBe("missing_expected_command_seq");

    // 2. While `resume_active` verifies V1 (paused), rotate to V2 -> V1's late 401 MUST NOT invalidate V2!
    const seqAfterStop = ((await cli.call("get_state")) as { commandSeq: number }).commandSeq;
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      expectedCommandSeq: seqAfterStop,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-v1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 10 * 60_000 },
    });
    const seqActive = ((await cli.call("get_state")) as { commandSeq: number }).commandSeq;
    pauseResumeVerify = true;
    const resumeReq = cli.call("resume_active", { interactive: true, expectedCommandSeq: seqActive });
    await resumeVerifyStarted;
    await daemon.refreshSessionIfNeeded(true);
    expect(daemon.getSessionSnapshot().token).toBe("tok-v2");
    releaseResumeVerify();
    const resumeRes = (await resumeReq) as { resumed: boolean; reason?: string };
    expect(resumeRes.resumed).toBe(false);
    expect(resumeRes.reason).toBe("rotated_concurrently");
    expect(daemon.getSessionSnapshot().state).toBe("active");
    expect(daemon.getSessionSnapshot().token).toBe("tok-v2");

    // 3. Rotation occurring while `set_session` is waiting on `control.lock` MUST reject INSIDE `beforeCommit`
    //    WITHOUT advancing `commandSeq` (S2.16)!
    const seqBeforeLockRace = daemon.locks.readDesiredState().commandSeq;
    let lockAcquired!: () => void;
    const lockAcquiredPromise = new Promise<void>((r) => { lockAcquired = r; });
    let releaseLock!: () => void;
    const lockGate = new Promise<void>((r) => { releaseLock = r; });
    let submitEntered!: () => void;
    const submitEnteredPromise = new Promise<void>((r) => { submitEntered = r; });
    const origSubmitResume = daemon.locks.submitResumeActive.bind(daemon.locks);
    daemon.locks.submitResumeActive = (async (input) => {
      submitEntered();
      return origSubmitResume(input);
    }) as typeof daemon.locks.submitResumeActive;
    const holder = daemon.locks.withControlLock(async () => {
      lockAcquired();
      await lockGate;
    });
    let racingRes!: { accepted: boolean; reason?: string };
    try {
      await lockAcquiredPromise;
      const racingSetSession = cli.call("set_session", {
        interactive: true,
        isNewLogin: false,
        expectedCommandSeq: seqBeforeLockRace,
        session: { origin: "https://core.example.com", name: "PC", token: "tok-v2-stale-write", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 9_000_000 },
      });
      // Wait deterministically until `set_session` has captured `beforeRecord` and entered `submitResumeActive` (blocked on `control.lock`)!
      await submitEnteredPromise;
      const internalRec = (daemon as unknown as { sessionRecord: Record<string, unknown> & { tokenVersion: number; token: string } | null }).sessionRecord;
      expect(internalRec).not.toBeNull();
      // Replace the entire `sessionRecord` object (matching real `refreshSessionIfNeeded`, NEVER mutating `beforeRecord` in place, S2.16)!
      (daemon as unknown as { sessionRecord: Record<string, unknown> }).sessionRecord = {
        ...internalRec!,
        tokenVersion: internalRec!.tokenVersion + 1,
        token: "tok-v3",
      };
      releaseLock();
      await holder;
      racingRes = (await racingSetSession) as { accepted: boolean; reason?: string };
    } finally {
      daemon.locks.submitResumeActive = origSubmitResume;
      releaseLock();
    }
    expect(racingRes.accepted).toBe(false);
    expect(racingRes.reason).toBe("rotated_concurrently");
    expect(daemon.locks.readDesiredState().commandSeq).toBe(seqBeforeLockRace);
    expect(daemon.getSessionSnapshot().token).toBe("tok-v3");
  });

  it("refuses stale session.bin (older gen or same-gen older tokenVersion) and refuses elevating legacy connection.bin during crash recovery without advancing commandSeq (S2.16)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    // (a) Authoritative `session.bin` missing, old legacy `connection.bin` (unversioned Account A) present,
    //     while `desired-state.json` is already at loginGeneration=2 -> MUST NOT elevate A to gen=2 or revive A!
    const legacyDir = makeTempDir("nex-s216-legacy-");
    writeFileSync(
      path.join(legacyDir, "connection.bin"),
      safeStorage.encryptString(JSON.stringify({
        sessionId: "sess-A-legacy",
        coreId: "core-A",
        origin: "https://core-a.example.com",
        name: "PC",
        token: "tok-A-legacy",
        expiresAt: Date.now() + 3_600_000,
      })),
    );
    const legacyLocks = new ProfileLockManager(legacyDir);
    await legacyLocks.submitResumeActive({ loginGeneration: 2, tokenVersion: 1, interactiveUserAction: true });
    const legacySeqBefore = legacyLocks.readDesiredState().commandSeq;
    let legacyRevived = false;
    const legacyEndpoint = makeTestIpcEndpoint(legacyDir, "s216-leg");
    const legacyDaemon = new NexBotDesktopDaemon({
      profileDir: legacyDir,
      safeStorage,
      ipcEndpoint: legacyEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async () => {
        legacyRevived = true;
        return { authenticated: true, sessionId: "sess-A-legacy", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => legacyDaemon.releaseAndClose());
    await legacyDaemon.start();
    expect(legacyDaemon.getSessionSnapshot().state).toBe("logged_out");
    expect(existsSync(path.join(legacyDir, "daemon", "session.bin"))).toBe(false);
    expect(legacyRevived).toBe(false);
    const legCli = new DaemonIpcClient({ endpoint: legacyEndpoint, platform: "linux" });
    cleanups.push(() => legCli.close());
    await legCli.connect();
    const legResume = (await legCli.call("resume_active", {
      interactive: true,
      expectedCommandSeq: legacySeqBefore,
    })) as { resumed: boolean; reason?: string };
    expect(legResume.resumed).toBe(false);
    expect(legResume.reason).toBe("no_valid_session");
    expect(legacyLocks.readDesiredState().commandSeq).toBe(legacySeqBefore);
    expect(legacyRevived).toBe(false);

    // (b) `session.bin` has same generation (`loginGeneration=1`) but stale `tokenVersion=1`,
    //     while `desired-state.json` is already at `loginGeneration=1, tokenVersion=2` -> MUST refuse revival & keep commandSeq unchanged!
    const sameGenOldVerDir = makeTempDir("nex-s216-oldver-");
    mkdirSync(path.join(sameGenOldVerDir, "daemon"), { recursive: true });
    writeFileSync(
      path.join(sameGenOldVerDir, "daemon", "session.bin"),
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        loginGeneration: 1,
        tokenVersion: 1,
        sessionId: "sess-v1-stale",
        coreId: "core-1",
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-v1-stale",
        expiresAt: Date.now() + 3_600_000,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const oldVerLocks = new ProfileLockManager(sameGenOldVerDir);
    await oldVerLocks.submitResumeActive({ loginGeneration: 1, tokenVersion: 2, interactiveUserAction: true });
    const oldVerSeqBefore = oldVerLocks.readDesiredState().commandSeq;
    let oldVerRevived = false;
    const oldVerEndpoint = makeTestIpcEndpoint(sameGenOldVerDir, "s216-oldver");
    const oldVerDaemon = new NexBotDesktopDaemon({
      profileDir: sameGenOldVerDir,
      safeStorage,
      ipcEndpoint: oldVerEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async () => {
        oldVerRevived = true;
        return { authenticated: true, sessionId: "sess-v1-stale", coreId: "core-1", expiresAt: Date.now() + 3_600_000 };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => oldVerDaemon.releaseAndClose());
    await oldVerDaemon.start();
    expect(oldVerDaemon.getSessionSnapshot().state).toBe("logged_out");
    expect(oldVerRevived).toBe(false);
    const ovCli = new DaemonIpcClient({ endpoint: oldVerEndpoint, platform: "linux" });
    cleanups.push(() => ovCli.close());
    await ovCli.connect();
    const ovResume = (await ovCli.call("resume_active", {
      interactive: true,
      expectedCommandSeq: oldVerSeqBefore,
    })) as { resumed: boolean; reason?: string };
    expect(ovResume.resumed).toBe(false);
    expect(ovResume.reason).toBe("no_valid_session");
    expect(oldVerLocks.readDesiredState().commandSeq).toBe(oldVerSeqBefore);
    expect(oldVerRevived).toBe(false);

    // (c) Crash mid account switch (`desired-state.json` at loginGeneration=2, `session.bin` still A at loginGeneration=1):
    //     restarted Daemon MUST refuse A's stale credential without advancing `commandSeq`!
    const crashSwitchDir = makeTempDir("nex-s216-crash-switch-");
    mkdirSync(path.join(crashSwitchDir, "daemon"), { recursive: true });
    writeFileSync(
      path.join(crashSwitchDir, "daemon", "session.bin"),
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        loginGeneration: 1,
        tokenVersion: 1,
        sessionId: "sess-A-old",
        coreId: "core-A",
        origin: "https://core-a.example.com",
        name: "PC",
        token: "tok-A-old",
        expiresAt: Date.now() + 3_600_000,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const crashSwitchLocks = new ProfileLockManager(crashSwitchDir);
    await crashSwitchLocks.submitResumeActive({ loginGeneration: 2, tokenVersion: 1, interactiveUserAction: true });
    const crashSeqBefore = crashSwitchLocks.readDesiredState().commandSeq;
    let revivedA = false;
    const crashSwitchEndpoint = makeTestIpcEndpoint(crashSwitchDir, "s216-csw");
    const crashSwitchDaemon = new NexBotDesktopDaemon({
      profileDir: crashSwitchDir,
      safeStorage,
      ipcEndpoint: crashSwitchEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async () => {
        revivedA = true;
        return { authenticated: true, sessionId: "sess-A-old", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => crashSwitchDaemon.releaseAndClose());
    await crashSwitchDaemon.start();
    expect(crashSwitchDaemon.getSessionSnapshot().state).toBe("logged_out");
    expect(revivedA).toBe(false);
    const csCli = new DaemonIpcClient({ endpoint: crashSwitchEndpoint, platform: "linux" });
    cleanups.push(() => csCli.close());
    await csCli.connect();
    const csResume = (await csCli.call("resume_active", {
      interactive: true,
      expectedCommandSeq: crashSeqBefore,
    })) as { resumed: boolean; reason?: string };
    expect(csResume.resumed).toBe(false);
    expect(csResume.reason).toBe("no_valid_session");
    expect(crashSwitchLocks.readDesiredState().commandSeq).toBe(crashSeqBefore);
    expect(revivedA).toBe(false);
  });

  it("surfaces unconfirmed remote revocation, blocks resume_active on revokeOnly token, keeps >32 entries, and merges mid-flush appends (S2.19 / R4.03)", async () => {
    const profileDir = makeTempDir("nex-s219-merge-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let allowRevoke = false;
    let pauseOnLogout2RevokeCall = 0;
    let logout2RevokeSeq = 0;
    let flushRevokeEntered!: () => void;
    const flushRevokeEnteredPromise = new Promise<void>((r) => { flushRevokeEntered = r; });
    let releaseFlushRevoke!: () => void;
    const flushRevokeGate = new Promise<void>((r) => { releaseFlushRevoke = r; });

    const endpoint = makeTestIpcEndpoint(profileDir, "s219-m");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_reqOrigin, route) => {
        if (route === "/api/session") {
          return { authenticated: true, sessionId: "s1", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") {
          return { sync: { coreId: "ws-A" }, devices: [] };
        }
        if (route === "/api/devices") {
          return { deviceId: "dev-219", token: "dt-219", credentialId: "cred-219" };
        }
        if (route === "/api/devices/revoke") {
          if (!allowRevoke) return { revoked: false, reason: "temporary_lock" };
          if (pauseOnLogout2RevokeCall > 0) {
            logout2RevokeSeq += 1;
            if (logout2RevokeSeq === pauseOnLogout2RevokeCall) {
              pauseOnLogout2RevokeCall = 0;
              flushRevokeEntered();
              await flushRevokeGate;
            }
          }
          return { revoked: true };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core-a.example.com", name: "PC", token: "tok-1", coreId: "core-A", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-219", 3_000, "s219 bind");

    // 1. First logout fails every attempt -> unconfirmed, retains pending-revokes.json AND marks session.bin `revokeOnly: true`
    const logoutRes1 = (await cli.call("logout")) as { verified: boolean; revoked?: boolean; revokeStatus?: string; failedRevokeDeviceIds?: string[] };
    expect(logoutRes1.verified).toBe(true);
    expect(logoutRes1.revoked).toBe(false);
    expect(logoutRes1.revokeStatus).toBe("unconfirmed");
    expect(logoutRes1.failedRevokeDeviceIds).toEqual(["dev-219"]);
    const pendingFile = path.join(profileDir, "daemon", "pending-revokes.json");
    expect(existsSync(pendingFile)).toBe(true);
    const savedAfterFail = JSON.parse(safeStorage.decryptString(readFileSync(path.join(profileDir, "daemon", "session.bin")))) as { revokeOnly?: boolean };
    expect(savedAfterFail.revokeOnly).toBe(true);
    const reviveBlocked = (await cli.call("resume_active", {
      interactive: true,
      expectedCommandSeq: daemon.locks.readDesiredState().commandSeq,
    })) as { resumed: boolean; reason?: string };
    expect(reviveBlocked.resumed).toBe(false);
    expect(reviveBlocked.reason).toBe("no_valid_session");

    // 2. Seed >32 entries (34 extra across another origin -> 35 total) to prove ZERO truncation at 32!
    await daemon.locks.withControlLock(() => {
      const list = JSON.parse(readFileSync(pendingFile, "utf8")) as Array<Record<string, unknown>>;
      for (let i = 0; i < 34; i += 1) {
        list.push({
          origin: "https://other.example.com",
          deviceId: `dev-extra-${i}`,
          expectedCredentialId: `cred-extra-${i}`,
          recordedAt: Date.now() + i,
        });
      }
      writeFileSync(pendingFile, JSON.stringify(list, null, 2));
    });

    // 3. Explicit retry bound to A's `expectedIdentity`, paused mid-flush while `dev-concurrent` is appended under `control.lock`
    allowRevoke = true;
    logout2RevokeSeq = 0;
    pauseOnLogout2RevokeCall = 2;
    const logout2Promise = cli.call("logout", {
      expectedIdentity: {
        origin: "https://core-a.example.com",
        coreId: "core-A",
        sessionId: "s1",
        loginGeneration: 1,
        tokenVersion: 1,
        expectedCommandSeq: daemon.locks.readDesiredState().commandSeq,
      },
    });
    try {
      await flushRevokeEnteredPromise;
      await daemon.locks.withControlLock(() => {
        const cur = JSON.parse(readFileSync(pendingFile, "utf8")) as Array<Record<string, unknown>>;
        cur.push({
          origin: "https://concurrent.example.com",
          deviceId: "dev-concurrent",
          expectedCredentialId: "cred-concurrent",
          recordedAt: Date.now(),
        });
        writeFileSync(pendingFile, JSON.stringify(cur, null, 2));
      });
    } finally {
      releaseFlushRevoke();
    }
    const logoutRes2 = (await logout2Promise) as { verified: boolean; revoked?: boolean; revokeStatus?: string; failedRevokeDeviceIds?: string[] };
    expect(logoutRes2.verified).toBe(true);
    expect(logoutRes2.revoked).toBe(true);
    expect(logoutRes2.revokeStatus).toBe("confirmed");
    expect(logoutRes2.failedRevokeDeviceIds).toEqual([]);
    const afterMerge = JSON.parse(readFileSync(pendingFile, "utf8")) as Array<{ deviceId?: string }>;
    expect(afterMerge.some((e) => e.deviceId === "dev-219")).toBe(false);
    expect(afterMerge.some((e) => e.deviceId === "dev-concurrent")).toBe(true);
    expect(afterMerge).toHaveLength(35);
    expect(existsSync(path.join(profileDir, "daemon", "session.bin"))).toBe(false);
  });

  it("isolates Account A failed logout from Account B normal stop_all and retries A conditionally after A re-logs in with new session and binding (S2.19 / R4.03)", async () => {
    const profileDir = makeTempDir("nex-s219-cross-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let allowRevoke = false;
    let aPairCount = 0;
    const boundByOrigin = new Map<string, Array<{ id: string; status: string; credential_id: string }>>([
      ["https://core-a.example.com", []],
      ["https://core-b.example.com", []],
    ]);
    const seenRevokeBodies: Array<{ origin: string; body: Record<string, unknown> }> = [];
    const endpoint = makeTestIpcEndpoint(profileDir, "s219-x");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (reqOrigin, route, body) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          if (tok === "tok-B") return { authenticated: true, sessionId: "sB", coreId: "core-B", expiresAt: Date.now() + 3_600_000 };
          return { authenticated: true, sessionId: tok === "tok-A2" ? "sA2" : "sA1", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") {
          return {
            sync: { coreId: reqOrigin.includes("core-b") ? "ws-B" : "ws-A" },
            devices: boundByOrigin.get(reqOrigin) ?? [],
          };
        }
        if (route === "/api/devices") {
          if (reqOrigin.includes("core-b")) {
            boundByOrigin.set(reqOrigin, [{ id: "dev-B", status: "bound", credential_id: "cred-B" }]);
            return { deviceId: "dev-B", token: "dt-B", credentialId: "cred-B" };
          }
          aPairCount += 1;
          const devId = aPairCount === 1 ? "dev-A-1" : "dev-A-2";
          const credId = aPairCount === 1 ? "cred-A-1" : "cred-A-2";
          boundByOrigin.set(reqOrigin, [{ id: devId, status: "bound", credential_id: credId }]);
          return { deviceId: devId, token: `dt-${devId}`, credentialId: credId };
        }
        if (route === "/api/devices/revoke") {
          const b = (body ?? {}) as Record<string, unknown>;
          seenRevokeBodies.push({ origin: reqOrigin, body: b });
          if (!allowRevoke) return { revoked: false, reason: "temporary_lock" };
          const list = boundByOrigin.get(reqOrigin) ?? [];
          const hit = list.find((d) => d.id === b.id && d.credential_id === b.expectedCredentialId);
          if (hit) {
            boundByOrigin.set(reqOrigin, list.filter((d) => d !== hit));
            return { revoked: true };
          }
          return { revoked: false, reason: "credential_mismatch" };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();

    // 1. Account A logs in with sA1, binds dev-A-1 / cred-A-1, then fails logout -> pending revoke recorded.
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core-a.example.com", name: "PC", token: "tok-A1", coreId: "core-A", sessionId: "sA1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-A-1", 3_000, "s219 A1 bind");
    const logoutAFail = (await cli.call("logout")) as { verified: boolean; revoked?: boolean };
    expect(logoutAFail.verified).toBe(true);
    expect(logoutAFail.revoked).toBe(false);
    const pendingFile = path.join(profileDir, "daemon", "pending-revokes.json");
    expect(existsSync(pendingFile)).toBe(true);

    // 2. Account B logs in directly -> B executes normal `stop_all` (revoke: false):
    //    ZERO revocations for B, and A's pending revoke stays intact!
    const seqAfterAFail = daemon.locks.readDesiredState().commandSeq;
    const loginB = (await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      expectedCommandSeq: seqAfterAFail,
      session: { origin: "https://core-b.example.com", name: "PC", token: "tok-B", coreId: "core-B", sessionId: "sB", expiresAt: Date.now() + 3_600_000 },
    })) as { accepted: boolean };
    expect(loginB.accepted).toBe(true);
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-B", 3_000, "s219 B bind");
    const revokesBeforeBStop = seenRevokeBodies.length;
    const stopB = await daemon.executeStopIntent("stopped_by_user", { reason: "normal_stop_b", revoke: false });
    expect(stopB.verified).toBe(true);
    expect(stopB.revoked).toBeUndefined();
    expect(seenRevokeBodies.slice(revokesBeforeBStop).filter((r) => r.origin.includes("core-b") || r.body.id === "dev-B")).toEqual([]);
    const pendingAfterBStop = JSON.parse(readFileSync(pendingFile, "utf8")) as Array<{ deviceId?: string; expectedCredentialId?: string }>;
    expect(pendingAfterBStop.some((e) => e.deviceId === "dev-A-1" && e.expectedCredentialId === "cred-A-1")).toBe(true);

    // 3. Account A re-logs in with NEW session `sA2` (and old binding `dev-A-1` revoked on Core / new pairing `dev-A-2` / `cred-A-2`):
    //    `/api/state` reflects real bound devices -> new binding succeeds (`dev-A-2`) AND A's old pending revoke
    //    retries conditionally with exact `expectedCredentialId: "cred-A-1"` and clears without revoking `cred-A-2`!
    allowRevoke = true;
    const seqBeforeARetry = daemon.locks.readDesiredState().commandSeq;
    const loginA2 = (await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      expectedCommandSeq: seqBeforeARetry,
      session: { origin: "https://core-a.example.com", name: "PC", token: "tok-A2", coreId: "core-A", sessionId: "sA2", expiresAt: Date.now() + 3_600_000 },
    })) as { accepted: boolean };
    expect(loginA2.accepted).toBe(true);
    await waitUntil(async () => !existsSync(pendingFile), 3_000, "s219 A pending settled");
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-A-2", 3_000, "s219 A2 new bind");
    expect(seenRevokeBodies.some((r) => r.body.id === "dev-A-1" && r.body.expectedCredentialId === "cred-A-1")).toBe(true);
    expect(seenRevokeBodies.some((r) => r.body.expectedCredentialId === "cred-A-2")).toBe(false);
    expect((boundByOrigin.get("https://core-a.example.com") ?? []).some((d) => d.id === "dev-A-2" && d.credential_id === "cred-A-2")).toBe(true);
  });

  it("reconciles same-round logout replay consistently across response, pending-revokes.json, and session.bin (R4.03)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const sameRoundProfile = makeTempDir("nex-r403-sameround-");
    let srRevokeCalls = 0;
    const srEndpoint = makeTestIpcEndpoint(sameRoundProfile, "r403-sr");
    const srDaemon = new NexBotDesktopDaemon({
      profileDir: sameRoundProfile,
      safeStorage,
      ipcEndpoint: srEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s-sr", coreId: "c-sr", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-sr" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-sr", token: "dt-sr", credentialId: "cred-sr" };
        if (route === "/api/devices/revoke") {
          srRevokeCalls += 1;
          return srRevokeCalls === 1 ? { revoked: false, reason: "transient_once" } : { revoked: true };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => srDaemon.releaseAndClose());
    await srDaemon.start();
    const srCli = new DaemonIpcClient({ endpoint: srEndpoint, platform: "linux" });
    cleanups.push(() => srCli.close());
    await srCli.connect();
    await srCli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core-sr.example.com", name: "PC", token: "tok-sr", coreId: "c-sr", sessionId: "s-sr", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await srCli.call("get_state")) as { deviceId?: string }).deviceId === "dev-sr", 3_000, "r403-sr bind");
    const srLogout = (await srCli.call("logout")) as { verified: boolean; revoked?: boolean; revokeStatus?: string; failedRevokeDeviceIds?: string[] };
    expect(srRevokeCalls).toBe(2);
    expect(srLogout.verified).toBe(true);
    expect(srLogout.revoked).toBe(true);
    expect(srLogout.revokeStatus).toBe("confirmed");
    expect(srLogout.failedRevokeDeviceIds).toEqual([]);
    expect(existsSync(path.join(sameRoundProfile, "daemon", "pending-revokes.json"))).toBe(false);
    expect(existsSync(path.join(sameRoundProfile, "daemon", "session.bin"))).toBe(false);
  });

  it("skips late Account A logout after GUI reconnects to newly logged-in Account B without spawning or hurting B (S2.19 / R6.03)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const daemonModule = await import("./desktop-daemon.ts");
    const profile1 = makeTempDir("nex-s219-race1-");
    const revokes1: Array<Record<string, unknown>> = [];
    let bNode1: ReturnType<typeof makeTestDeviceNode> | null = null;
    let spawnCalls1 = 0;
    const ep1 = makeTestIpcEndpoint(profile1, "s219-r1");
    const daemon1 = new NexBotDesktopDaemon({
      profileDir: profile1,
      safeStorage,
      ipcEndpoint: ep1,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (reqOrigin, route, body) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          return tok === "tok-B"
            ? { authenticated: true, sessionId: "sess-B", coreId: "core-B", expiresAt: Date.now() + 3_600_000 }
            : { authenticated: true, sessionId: "sess-A", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") return { sync: { coreId: reqOrigin.includes("core-b") ? "ws-B" : "ws-A" }, devices: [] };
        if (route === "/api/devices") {
          return reqOrigin.includes("core-b")
            ? { deviceId: "dev-B", token: "dt-B", credentialId: "cred-B" }
            : { deviceId: "dev-A", token: "dt-A", credentialId: "cred-A" };
        }
        if (route === "/api/devices/revoke") {
          revokes1.push({ origin: reqOrigin, ...(body as Record<string, unknown>) });
          return { revoked: true };
        }
        return { ok: true };
      },
      createNode: (_dir, _key, _changed, nodeOrigin) => {
        const tn = makeTestDeviceNode();
        if (nodeOrigin?.includes("core-b")) bNode1 = tn;
        return tn;
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon1.releaseAndClose());
    await daemon1.start();

    const ctrlA = new ClientDaemonController({
      daemonModule,
      profileDir: profile1,
      runtime: { runtimeDir: profile1, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint: ep1,
      inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }),
      spawnImpl: () => {
        spawnCalls1 += 1;
        throw new Error("unexpected daemon spawn in reconnect test");
      },
    });
    cleanups.push(() => ctrlA.detach());
    expect(await ctrlA.ensureConnected({ spawnIfNeeded: false })).not.toBeNull();
    expect(spawnCalls1).toBe(0);
    await ctrlA.setSession(
      { origin: "https://core-a.example.com", name: "PC", token: "tok-A", coreId: "core-A", sessionId: "sess-A", expiresAt: Date.now() + 3_600_000 },
      { interactive: true, isNewLogin: true },
    );
    await waitUntil(() => daemon1.publicState().deviceId === "dev-A", 3_000, "s219-r1 A bind");
    // GUI disconnects while still holding sampled A snapshot; meanwhile B logs in on the same Daemon!
    ctrlA.closeConnection();
    const bCli1 = new DaemonIpcClient({ endpoint: ep1, platform: "linux", inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }) });
    cleanups.push(() => bCli1.close());
    await bCli1.connect();
    await bCli1.call("set_session", {
      interactive: true,
      isNewLogin: true,
      expectedCommandSeq: daemon1.locks.readDesiredState().commandSeq,
      session: { origin: "https://core-b.example.com", name: "PC", token: "tok-B", coreId: "core-B", sessionId: "sess-B", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemon1.publicState().deviceId === "dev-B", 3_000, "s219-r1 B bind");

    const lateLogoutReconnect = await ctrlA.logout(5_000);
    expect(lateLogoutReconnect.skipped).toBe(true);
    expect(lateLogoutReconnect.stage).toBe("skipped_session_mismatch");
    expect(spawnCalls1).toBe(0);
    expect(revokes1).toEqual([]);
    expect(bNode1!.stopAllCalls).toBe(0);
    expect(daemon1.getSessionSnapshot().state).toBe("active");
    expect(daemon1.getSessionSnapshot().token).toBe("tok-B");
    expect(daemon1.getSessionSnapshot().sessionId).toBe("sess-B");
  });

  it("skips queued Account A logout inside control.lock when Account B completes login first (S2.19 / R6.03)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const profile2 = makeTempDir("nex-s219-race2-");
    const revokes2: Array<Record<string, unknown>> = [];
    let bNode2: ReturnType<typeof makeTestDeviceNode> | null = null;
    const ep2 = makeTestIpcEndpoint(profile2, "s219-r2");
    const daemon2 = new NexBotDesktopDaemon({
      profileDir: profile2,
      safeStorage,
      ipcEndpoint: ep2,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (reqOrigin, route, body) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          return tok === "tok-B2"
            ? { authenticated: true, sessionId: "sess-B2", coreId: "core-B", expiresAt: Date.now() + 3_600_000 }
            : { authenticated: true, sessionId: "sess-A2", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") return { sync: { coreId: reqOrigin.includes("core-b") ? "ws-B" : "ws-A" }, devices: [] };
        if (route === "/api/devices") {
          return reqOrigin.includes("core-b")
            ? { deviceId: "dev-B2", token: "dt-B2", credentialId: "cred-B2" }
            : { deviceId: "dev-A2", token: "dt-A2", credentialId: "cred-A2" };
        }
        if (route === "/api/devices/revoke") {
          revokes2.push({ origin: reqOrigin, ...(body as Record<string, unknown>) });
          return { revoked: true };
        }
        return { ok: true };
      },
      createNode: (_dir, _key, _changed, nodeOrigin) => {
        const tn = makeTestDeviceNode();
        if (nodeOrigin?.includes("core-b")) bNode2 = tn;
        return tn;
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon2.releaseAndClose());
    await daemon2.start();
    const cli2 = new DaemonIpcClient({ endpoint: ep2, platform: "linux", inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }) });
    cleanups.push(() => cli2.close());
    await cli2.connect();
    await cli2.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core-a.example.com", name: "PC", token: "tok-A2", coreId: "core-A", sessionId: "sess-A2", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemon2.publicState().deviceId === "dev-A2", 3_000, "s219-r2 A bind");
    const snapA2 = daemon2.getSessionSnapshot();
    const seqA2 = daemon2.locks.readDesiredState().commandSeq;

    // Pause A's `submitStopIntent` RIGHT before acquiring `control.lock` so B finishes `set_session` first!
    let stopEntered!: () => void;
    const stopEnteredPromise = new Promise<void>((r) => { stopEntered = r; });
    let releaseStop!: () => void;
    const stopGate = new Promise<void>((r) => { releaseStop = r; });
    const origSubmitStop = daemon2.locks.submitStopIntent.bind(daemon2.locks);
    let interceptedOnce = false;
    daemon2.locks.submitStopIntent = (async (input) => {
      if (!interceptedOnce) {
        interceptedOnce = true;
        stopEntered();
        await stopGate;
      }
      return origSubmitStop(input);
    }) as typeof daemon2.locks.submitStopIntent;

    let queuedLogoutRes!: { skipped?: boolean; stage?: string; reason?: string };
    try {
      const aLogoutPromise = cli2.call("logout", {
        expectedIdentity: {
          origin: "https://core-a.example.com",
          coreId: "core-A",
          sessionId: "sess-A2",
          loginGeneration: snapA2.loginGeneration,
          tokenVersion: snapA2.tokenVersion,
          expectedCommandSeq: seqA2,
        },
      });
      await stopEnteredPromise;
      // B logs in completely while A's logout is waiting on `control.lock`!
      const bSetRes = (await cli2.call("set_session", {
        interactive: true,
        isNewLogin: true,
        expectedCommandSeq: seqA2,
        session: { origin: "https://core-b.example.com", name: "PC", token: "tok-B2", coreId: "core-B", sessionId: "sess-B2", expiresAt: Date.now() + 3_600_000 },
      })) as { accepted: boolean };
      expect(bSetRes.accepted).toBe(true);
      await waitUntil(() => daemon2.publicState().deviceId === "dev-B2", 3_000, "s219-r2 B bind");
      releaseStop();
      queuedLogoutRes = (await aLogoutPromise) as { skipped?: boolean; stage?: string; reason?: string };
    } finally {
      daemon2.locks.submitStopIntent = origSubmitStop;
      releaseStop();
    }
    expect(queuedLogoutRes.skipped).toBe(true);
    expect(queuedLogoutRes.stage).toBe("skipped_session_mismatch");
    expect(revokes2).toEqual([]);
    expect(bNode2!.stopAllCalls).toBe(0);
    expect(daemon2.getSessionSnapshot().state).toBe("active");
    expect(daemon2.getSessionSnapshot().token).toBe("tok-B2");
    const diskB2 = JSON.parse(safeStorage.decryptString(readFileSync(path.join(profile2, "daemon", "session.bin")))) as { sessionId?: string; token?: string };
    expect(diskB2.sessionId).toBe("sess-B2");
    expect(diskB2.token).toBe("tok-B2");
  });

  it("skips Account A logout offline control.lock fallback after IPC timeout when Account B already took over (S2.19 / R6.03)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const daemonModule = await import("./desktop-daemon.ts");
    const profile3 = makeTempDir("nex-s219-race3-");
    const revokes3: Array<Record<string, unknown>> = [];
    let bNode3: ReturnType<typeof makeTestDeviceNode> | null = null;
    let spawnCalls3 = 0;
    const ep3 = makeTestIpcEndpoint(profile3, "s219-r3");
    const daemon3 = new NexBotDesktopDaemon({
      profileDir: profile3,
      safeStorage,
      ipcEndpoint: ep3,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (reqOrigin, route, body) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          return tok === "tok-B3"
            ? { authenticated: true, sessionId: "sess-B3", coreId: "core-B", expiresAt: Date.now() + 3_600_000 }
            : { authenticated: true, sessionId: "sess-A3", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") return { sync: { coreId: reqOrigin.includes("core-b") ? "ws-B" : "ws-A" }, devices: [] };
        if (route === "/api/devices") {
          return reqOrigin.includes("core-b")
            ? { deviceId: "dev-B3", token: "dt-B3", credentialId: "cred-B3" }
            : { deviceId: "dev-A3", token: "dt-A3", credentialId: "cred-A3" };
        }
        if (route === "/api/devices/revoke") {
          revokes3.push({ origin: reqOrigin, ...(body as Record<string, unknown>) });
          return { revoked: true };
        }
        return { ok: true };
      },
      createNode: (_dir, _key, _changed, nodeOrigin) => {
        const tn = makeTestDeviceNode();
        if (nodeOrigin?.includes("core-b")) bNode3 = tn;
        return tn;
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon3.releaseAndClose());
    await daemon3.start();

    const ctrlTimeout = new ClientDaemonController({
      daemonModule,
      profileDir: profile3,
      runtime: { runtimeDir: profile3, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint: ep3,
      inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }),
      spawnImpl: () => {
        spawnCalls3 += 1;
        throw new Error("unexpected daemon spawn in IPC timeout fallback test");
      },
    });
    cleanups.push(() => ctrlTimeout.detach());
    expect(await ctrlTimeout.ensureConnected({ spawnIfNeeded: false })).not.toBeNull();
    expect(spawnCalls3).toBe(0);
    await ctrlTimeout.setSession(
      { origin: "https://core-a.example.com", name: "PC", token: "tok-A3", coreId: "core-A", sessionId: "sess-A3", expiresAt: Date.now() + 3_600_000 },
      { interactive: true, isNewLogin: true },
    );
    await waitUntil(() => daemon3.publicState().deviceId === "dev-A3", 3_000, "s219-r3 A bind");
    const snapA3 = daemon3.getSessionSnapshot();
    const seqA3 = daemon3.locks.readDesiredState().commandSeq;

    // Account B takes over on Daemon while `ctrlTimeout` still holds a timed-out IPC client stub for A!
    const cliB3 = new DaemonIpcClient({ endpoint: ep3, platform: "linux", inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }) });
    cleanups.push(() => cliB3.close());
    await cliB3.connect();
    await cliB3.call("set_session", {
      interactive: true,
      isNewLogin: true,
      expectedCommandSeq: seqA3,
      session: { origin: "https://core-b.example.com", name: "PC", token: "tok-B3", coreId: "core-B", sessionId: "sess-B3", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemon3.publicState().deviceId === "dev-B3", 3_000, "s219-r3 B bind");

    // Replace connected IPC client with a timing-out stub (simulating lost/hung IPC right before logout falls back to `control.lock`)!
    (ctrlTimeout as unknown as { client: { isConnected: boolean; call: () => Promise<unknown>; close: () => void } }).client = {
      isConnected: true,
      call: async () => { throw new Error("IPC timeout"); },
      close: () => {},
    };
    (ctrlTimeout as unknown as { lastSession: Record<string, unknown> }).lastSession = {
      state: "active",
      origin: "https://core-a.example.com",
      coreId: "core-A",
      sessionId: "sess-A3",
      token: "tok-A3",
      loginGeneration: snapA3.loginGeneration,
      tokenVersion: snapA3.tokenVersion,
    };
    const timeoutFallbackRes = await ctrlTimeout.logout(2_000, {
      expectedIdentity: {
        origin: "https://core-a.example.com",
        coreId: "core-A",
        sessionId: "sess-A3",
        loginGeneration: snapA3.loginGeneration,
        tokenVersion: snapA3.tokenVersion,
        expectedCommandSeq: seqA3,
      },
    });
    expect(timeoutFallbackRes.skipped).toBe(true);
    expect(timeoutFallbackRes.stage).toBe("skipped_session_mismatch");
    expect(spawnCalls3).toBe(0);
    expect(revokes3).toEqual([]);
    expect(bNode3!.stopAllCalls).toBe(0);
    expect(daemon3.getSessionSnapshot().state).toBe("active");
    expect(daemon3.getSessionSnapshot().token).toBe("tok-B3");
    expect(daemon3.locks.readDesiredState().desiredState).toBe("active");
  });

  it("fails closed without wiping pending-revokes.json on read/parse/lock/binding/enum failures, catches background flush rejections, and detects same-account concurrent appends (R5.01)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    // (a) Real disk concurrent append during network wait followed by re-read corruption inside `control.lock`:
    //     MUST preserve original file untouched and return `revoked: false`, then recover once readable!
    const profileA = makeTempDir("nex-r501-corrupt-merge-");
    const pendingFileA = path.join(profileA, "daemon", "pending-revokes.json");
    let allowRevokeA = false;
    let pauseMergeCall = 0;
    let revokeCallSeq = 0;
    let enteredPause!: () => void;
    const enteredPausePromise = new Promise<void>((r) => { enteredPause = r; });
    let releasePause!: () => void;
    const pauseGate = new Promise<void>((r) => { releasePause = r; });
    const epA = makeTestIpcEndpoint(profileA, "r501-a");
    const daemonA = new NexBotDesktopDaemon({
      profileDir: profileA,
      safeStorage,
      ipcEndpoint: epA,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-r501", token: "dt-1", credentialId: "cred-r501" };
        if (route === "/api/devices/revoke") {
          if (!allowRevokeA) return { revoked: false, reason: "offline" };
          revokeCallSeq += 1;
          if (pauseMergeCall > 0 && revokeCallSeq === pauseMergeCall) {
            pauseMergeCall = 0;
            enteredPause();
            await pauseGate;
          }
          return { revoked: true };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemonA.releaseAndClose());
    await daemonA.start();
    const cliA = new DaemonIpcClient({ endpoint: epA, platform: "linux" });
    cleanups.push(() => cliA.close());
    await cliA.connect();
    await cliA.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemonA.publicState().deviceId === "dev-r501", 3_000, "r501-a bind");
    const fail1 = (await cliA.call("logout")) as { revoked?: boolean };
    expect(fail1.revoked).toBe(false);
    expect(existsSync(pendingFileA)).toBe(true);

    // Pause mid-flush during retry: FIRST write a real concurrent append (`dev-other-keep`) to disk `pending-revokes.json`,
    // THEN corrupt the file right before lock merge -> merge MUST NOT delete or overwrite it!
    allowRevokeA = true;
    revokeCallSeq = 0;
    pauseMergeCall = 2;
    const corruptedRaw = "{corrupted-mid-merge";
    let appendedValidList: Array<Record<string, unknown>> = [];
    const logoutDuringCorrupt = cliA.call("logout");
    try {
      await enteredPausePromise;
      const diskBeforeAppend = JSON.parse(readFileSync(pendingFileA, "utf8")) as Array<Record<string, unknown>>;
      appendedValidList = [
        ...diskBeforeAppend,
        {
          origin: "https://other.example.com",
          deviceId: "dev-other-keep",
          expectedCredentialId: "cred-other-keep",
          recordedAt: Date.now(),
        },
      ];
      // Write concurrently appended entry to disk during network wait, then inject lock-merge corruption!
      writeFileSync(pendingFileA, JSON.stringify(appendedValidList, null, 2));
      expect((JSON.parse(readFileSync(pendingFileA, "utf8")) as unknown[]).length).toBe(2);
      writeFileSync(pendingFileA, corruptedRaw);
    } finally {
      releasePause();
    }
    const corruptMergeRes = (await logoutDuringCorrupt) as { revoked?: boolean; revokeStatus?: string };
    expect(corruptMergeRes.revoked).toBe(false);
    expect(corruptMergeRes.revokeStatus).toBe("unconfirmed");
    expect(existsSync(pendingFileA)).toBe(true);
    expect(readFileSync(pendingFileA, "utf8")).toBe(corruptedRaw);

    // (b) Pre-existing corrupt JSON `pending-revokes.json` on retry -> preserved untouched & `revoked: false`!
    const corruptInitialRes = (await cliA.call("logout")) as { revoked?: boolean; revokeStatus?: string };
    expect(corruptInitialRes.revoked).toBe(false);
    expect(corruptInitialRes.revokeStatus).toBe("unconfirmed");
    expect(readFileSync(pendingFileA, "utf8")).toBe(corruptedRaw);

    // (e) Restore readable JSON containing BOTH original + concurrently appended entry ->
    //     retry removes ONLY target credential (`dev-r501`) and preserves `dev-other-keep`!
    writeFileSync(pendingFileA, JSON.stringify(appendedValidList, null, 2));
    const recoveredRes = (await cliA.call("logout")) as { verified: boolean; revoked?: boolean; revokeStatus?: string };
    expect(recoveredRes.verified).toBe(true);
    expect(recoveredRes.revoked).toBe(true);
    expect(recoveredRes.revokeStatus).toBe("confirmed");
    const remainingEntries = JSON.parse(readFileSync(pendingFileA, "utf8")) as Array<{ deviceId?: string }>;
    expect(remainingEntries.some((e) => e.deviceId === "dev-r501")).toBe(false);
    expect(remainingEntries.some((e) => e.deviceId === "dev-other-keep")).toBe(true);

    // (f) Concurrent append of a SAME-ACCOUNT different-credential pending revoke during `flushPendingRevokes`
    //     network wait -> logout MUST return `revoked: false` with the newly appended device listed, then settle on next retry!
    const profileSame = makeTempDir("nex-r501-sameacct-");
    const pendingFileSame = path.join(profileSame, "daemon", "pending-revokes.json");
    let sameRevokeStage = 0;
    let sameEntered!: () => void;
    const sameEnteredPromise = new Promise<void>((r) => { sameEntered = r; });
    let sameRelease!: () => void;
    const sameGate = new Promise<void>((r) => { sameRelease = r; });
    const revokedCredsSame: string[] = [];
    const epSame = makeTestIpcEndpoint(profileSame, "r501-same");
    const daemonSame = new NexBotDesktopDaemon({
      profileDir: profileSame,
      safeStorage,
      ipcEndpoint: epSame,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route, body) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s-same", coreId: "c-same", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-same" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-same-1", token: "dt-same-1", credentialId: "cred-same-1" };
        if (route === "/api/devices/revoke") {
          const cred = String((body as { expectedCredentialId?: string })?.expectedCredentialId ?? "");
          if (sameRevokeStage === 0) return { revoked: false, reason: "offline" };
          // The first retry revokes the on-disk binding. Append after the
          // pending-revoke flush itself has captured its snapshot.
          if (cred === "cred-same-1" && ++sameRevokeStage === 3) {
            sameEntered();
            await sameGate;
          }
          revokedCredsSame.push(cred);
          return { revoked: true };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemonSame.releaseAndClose());
    await daemonSame.start();
    const cliSame = new DaemonIpcClient({ endpoint: epSame, platform: "linux" });
    cleanups.push(() => cliSame.close());
    await cliSame.connect();
    await cliSame.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-same", coreId: "c-same", sessionId: "s-same", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemonSame.publicState().deviceId === "dev-same-1", 3_000, "r501-same bind");
    expect(((await cliSame.call("logout")) as { revoked?: boolean }).revoked).toBe(false);
    sameRevokeStage = 1;
    const sameLogout1 = cliSame.call("logout");
    try {
      await sameEnteredPromise;
      // Concurrently append a second pending revoke for the SAME `(origin, coreId)` with a different credentialId!
      const curList = JSON.parse(readFileSync(pendingFileSame, "utf8")) as Array<Record<string, unknown>>;
      curList.push({
        origin: "https://core.example.com",
        coreId: "c-same",
        deviceId: "dev-same-2",
        expectedCredentialId: "cred-same-2",
        recordedAt: Date.now(),
      });
      writeFileSync(pendingFileSame, JSON.stringify(curList, null, 2));
    } finally {
      sameRelease();
    }
    const sameRes1 = (await sameLogout1) as { revoked?: boolean; failedRevokeDeviceIds?: string[] };
    expect(sameRes1.revoked).toBe(false);
    expect(sameRes1.failedRevokeDeviceIds).toContain("dev-same-2");
    const sameRes2 = (await cliSame.call("logout")) as { verified: boolean; revoked?: boolean; failedRevokeDeviceIds?: string[] };
    expect(sameRes2.verified).toBe(true);
    expect(sameRes2.revoked).toBe(true);
    expect(sameRes2.failedRevokeDeviceIds).toEqual([]);
    expect(revokedCredsSame).toContain("cred-same-2");

    // (c) `control.lock` timeout during `flushPendingRevokes` -> returns unconfirmed AND deterministic background
    //     `connectDeviceIfActive` call hits the lock timeout with ZERO `unhandledRejection`!
    const profileC = makeTempDir("nex-r501-locktimeout-");
    mkdirSync(path.join(profileC, "daemon"), { recursive: true });
    writeFileSync(
      path.join(profileC, "daemon", "pending-revokes.json"),
      JSON.stringify([
        { origin: "https://core.example.com", coreId: "c1", deviceId: "dev-lock", expectedCredentialId: "cred-lock", recordedAt: Date.now() },
      ]),
    );
    const epC = makeTestIpcEndpoint(profileC, "r501-c");
    const daemonC = new NexBotDesktopDaemon({
      profileDir: profileC,
      safeStorage,
      ipcEndpoint: epC,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-live", token: "dt-1", credentialId: "cred-live" };
        if (route === "/api/devices/revoke") return { revoked: true };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemonC.releaseAndClose());
    await daemonC.start();
    const origWithControlLock = daemonC.locks.withControlLock.bind(daemonC.locks);
    const origSubmitResume = daemonC.locks.submitResumeActive.bind(daemonC.locks);
    const unhandled: unknown[] = [];
    const onUnhandled = (err: unknown) => { unhandled.push(err); };
    process.on("unhandledRejection", onUnhandled);
    try {
      daemonC.locks.withControlLock = (async () => {
        throw new DaemonLockError("timeout", "Simulated control.lock timeout");
      }) as typeof daemonC.locks.withControlLock;
      const flushRes = await (
        daemonC as unknown as {
          flushPendingRevokes: (s: Record<string, unknown>) => Promise<{ ok: boolean; error?: string }>;
        }
      ).flushPendingRevokes({
        version: 1,
        loginGeneration: 1,
        tokenVersion: 1,
        sessionId: "s1",
        coreId: "c1",
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-1",
        expiresAt: Date.now() + 3_600_000,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      });
      expect(flushRes.ok).toBe(false);
      expect(flushRes.error).toMatch(/timeout/i);
      expect(existsSync(path.join(profileC, "daemon", "pending-revokes.json"))).toBe(true);

      // Deterministic background path: allow ONLY `set_session`'s `submitResumeActive` lock call, then force
      // the background `connectDeviceIfActive -> flushPendingRevokes` lock call to throw `timeout` and prove it fired!
      let bgTimeoutHits = 0;
      let bgTimeoutFired!: () => void;
      const bgTimeoutPromise = new Promise<void>((r) => { bgTimeoutFired = r; });
      let failLockForBackgroundFlush = false;
      daemonC.locks.withControlLock = (async (fn, opts) => {
        if (failLockForBackgroundFlush) {
          bgTimeoutHits += 1;
          bgTimeoutFired();
          throw new DaemonLockError("timeout", "Simulated background control.lock timeout");
        }
        return origWithControlLock(fn, opts);
      }) as typeof daemonC.locks.withControlLock;

      daemonC.locks.submitResumeActive = (async (input) => {
        const r = await origSubmitResume(input);
        // Flip lock failure ON immediately after `submitResumeActive` commits, BEFORE `enqueueConnect()` runs `flushPendingRevokes`!
        failLockForBackgroundFlush = true;
        return r;
      }) as typeof daemonC.locks.submitResumeActive;

      const cliC = new DaemonIpcClient({ endpoint: epC, platform: "linux" });
      cleanups.push(() => cliC.close());
      await cliC.connect();
      await cliC.call("set_session", {
        interactive: true,
        isNewLogin: true,
        session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
      });
      await Promise.race([
        bgTimeoutPromise,
        new Promise<void>((_r, reject) => setTimeout(() => reject(new Error("background flush lock timeout was not hit")), 3_000)),
      ]);
      await new Promise((r) => setTimeout(r, 30));
      expect(bgTimeoutHits).toBeGreaterThanOrEqual(1);
      expect(existsSync(path.join(profileC, "daemon", "pending-revokes.json"))).toBe(true);
      expect(unhandled).toEqual([]);
    } finally {
      daemonC.locks.withControlLock = origWithControlLock;
      daemonC.locks.submitResumeActive = origSubmitResume;
      process.off("unhandledRejection", onUnhandled);
    }

    // (d) Known device revokes cleanly while another workspace has corrupt `binding.bin` OR symlinked workspace dir
    //     (enumeration/inspection failure) -> MUST fail closed (`revoked: false`, `unconfirmed`)!
    const profileD = makeTempDir("nex-r501-badbinding-");
    mkdirSync(path.join(profileD, "devices", "ws-corrupt"), { recursive: true });
    writeFileSync(path.join(profileD, "devices", "ws-corrupt", "binding.bin"), Buffer.from("not-valid-ciphertext"));
    const symTarget = makeTempDir("nex-r501-symtarget-");
    let createdSym = false;
    try {
      symlinkSync(symTarget, path.join(profileD, "devices", "ws-symlink"));
      createdSym = true;
    } catch {
      // Windows without symlink privilege falls back to corrupt binding coverage above.
    }
    const epD = makeTestIpcEndpoint(profileD, "r501-d");
    const daemonD = new NexBotDesktopDaemon({
      profileDir: profileD,
      safeStorage,
      ipcEndpoint: epD,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-ok" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-ok", token: "dt-ok", credentialId: "cred-ok" };
        if (route === "/api/devices/revoke") return { revoked: true };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemonD.releaseAndClose());
    await daemonD.start();
    const cliD = new DaemonIpcClient({ endpoint: epD, platform: "linux" });
    cleanups.push(() => cliD.close());
    await cliD.connect();
    await cliD.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemonD.publicState().deviceId === "dev-ok", 3_000, "r501-d bind");
    const badBindingLogout = (await cliD.call("logout")) as { revoked?: boolean; revokeStatus?: string; failedRevokeReasons?: Record<string, string> };
    expect(badBindingLogout.revoked).toBe(false);
    expect(badBindingLogout.revokeStatus).toBe("unconfirmed");
    expect(badBindingLogout.failedRevokeReasons?.["ws-corrupt"]).toBe("unreadable_binding");
    if (createdSym) {
      expect(badBindingLogout.failedRevokeReasons?.["ws-symlink"]).toBe("symlink_workspace_dir");
    }
  });

  function legacyDefaultInstall() {
    const base = makeTempDir("nex-legacy-default-");
    const installDir = path.join(base, "install");
    const profileDir = path.join(base, "roaming", "NexBotClient");
    const localAppData = path.join(base, "local");
    const opts = { installDir, profileDir, localAppData };
    mkdirSync(installDir);
    // Legacy Windows clients persisted devices before the install registry existed.
    mkdirSync(path.join(profileDir, "devices"), { recursive: true });
    registerInstallProfile(opts);
    const dir = path.join(localAppData, "NexBotClient", "install-profiles");
    const file = path.join(dir, readdirSync(dir).find((entry) => entry.endsWith(".json"))!);
    const list = () => listInstallProfilesStrict({ installDir, localAppData, fallbackProfileDir: profileDir });
    return { opts, file, dir, list };
  }

  it("repairs only a confirmed default installation and preserves its original registry (S2.24)", async () => {
    const { opts, file, dir, list } = legacyDefaultInstall();
    const original = readFileSync(file);
    expect(list()).toMatchObject({ ok: false, error: "registry_missing_on_used_install" });
    expect(canRepairDefaultInstallProfile(opts)).toBe(true);
    expect(readFileSync(file)).toEqual(original);
    expect(await repairDefaultInstallProfile({ ...opts, confirm: () => false })).toBe(false);
    expect(readFileSync(file)).toEqual(original);
    expect(await repairDefaultInstallProfile({ ...opts, confirm: async () => true })).toBe(true);
    expect(canRepairDefaultInstallProfile(opts)).toBe(false);
    expect(list()).toEqual({ ok: true, profiles: [opts.profileDir] });
    const backups = readdirSync(dir).filter((entry) => entry.endsWith(".bak"));
    expect(backups).toHaveLength(1);
    expect(readFileSync(path.join(dir, backups[0]!))).toEqual(original);
    registerInstallProfile(opts);
    expect(list().ok).toBe(true);
  });

  it("only relays a Windows repair confirmation once for the same GUI failure, version and login", async () => {
    const { opts } = legacyDefaultInstall();
    let clock = 1000;
    const exe = path.join(opts.installDir, "fixture.exe");
    writeFileSync(exe, "");
    const daemon = new NexBotDesktopDaemon({
      platform: "win32", appVersion: "0.1.4", profileName: "default", profileDir: opts.profileDir,
      guiExecutable: exe, uninstallerExecutable: exe, now: () => clock,
      safeStorage: createAesKeySafeStorage(randomBytes(32)),
      ipcEndpoint: makeTestIpcEndpoint(opts.profileDir, "upgrade"), ipcPolicy: { platform: "win32" },
    });
    const delivered: Array<Record<string, unknown>> = [];
    const reported: Array<Record<string, unknown>> = [];
    const auth = { loginGeneration: 1, sessionId: "fixture", origin: "https://fixture.invalid", coreId: "core", expiresAt: 2_000_000 };
    // Exercise the real dispatch and status paths with an attached synthetic GUI. No installer is run.
    const bridge = daemon as unknown as {
      subscribedGui: Set<number>;
      ipc: { broadcast(name: string, payload: Record<string, unknown>): void };
      sessionRecord: typeof auth;
      sessionState: string;
      runtime: { node: { sendNexBotUpgradeStatus(data: Record<string, unknown>): void } };
      handleRemoteNexBotUpgrade(request: { requestId: string; targetVersion: string; confirmDefaultProfileFor?: string }): void;
      handleIpcRequest(conn: { id: number; tier: string }, op: string, params: Record<string, unknown>): Promise<unknown>;
    };
    bridge.subscribedGui.add(1);
    bridge.ipc = { broadcast: (_, payload) => { delivered.push(payload); } };
    bridge.runtime = { node: { sendNexBotUpgradeStatus: data => { reported.push(data); } } };
    bridge.sessionState = "active";
    bridge.sessionRecord = auth;
    const request = (requestId: string, confirmDefaultProfileFor?: string, targetVersion = "0.1.5") =>
      bridge.handleRemoteNexBotUpgrade({ requestId, targetVersion, confirmDefaultProfileFor });
    const fail = (requestId: string, repairable = true) => bridge.handleIpcRequest(
      { id: 1, tier: "gui_trusted" }, "report_upgrade_status",
      { requestId, targetVersion: "0.1.5", phase: "failed", error: "registry_missing_on_used_install", canRepairDefaultProfile: repairable },
    );
    request("first");
    expect(delivered[0].confirmDefaultProfileFor).toBeUndefined();
    await fail("first");
    expect(reported.at(-1)?.canRepairDefaultProfile).toBe(true);
    request("changed", "first", "0.1.6");
    auth.loginGeneration++;
    request("stale", "first");
    expect(delivered).toHaveLength(1);
    request("second");
    await fail("second");
    request("confirmed", "second");
    expect(delivered.at(-1)).toMatchObject({ confirmDefaultProfileFor: "second", repairLoginGeneration: 2 });
    await fail("confirmed", false);
    request("replay", "second");
    expect(delivered).toHaveLength(3);
    request("last");
    await fail("last");
    clock += 600_001;
    request("expired", "last");
    expect(delivered).toHaveLength(4);
    expect(reported.at(-1)).toMatchObject({ requestId: "expired", phase: "failed" });
  });

  it("does not repair ambiguous, corrupt or concurrently changed install records (S2.24)", async () => {
    const { opts, file, dir, list } = legacyDefaultInstall();
    const original = readFileSync(file, "utf8");
    const reg = JSON.parse(original);
    const custom = path.join(opts.localAppData, "custom");
    const unexpected = () => { throw new Error("Unexpected confirmation"); };
    for (const bytes of [
      "{broken",
      JSON.stringify({ ...reg, installDir: custom }),
      JSON.stringify({ ...reg, incompleteReason: "unknown" }),
      JSON.stringify({ ...reg, profiles: [] }),
      JSON.stringify({ ...reg, profiles: [custom] }),
      JSON.stringify({ ...reg, profiles: [opts.profileDir, custom] }),
    ]) {
      writeFileSync(file, bytes);
      expect(canRepairDefaultInstallProfile(opts)).toBe(false);
      expect(await repairDefaultInstallProfile({ ...opts, confirm: unexpected })).toBe(false);
      expect(readFileSync(file, "utf8")).toBe(bytes);
    }
    writeFileSync(file, original);
    // Another GUI can register an unrelated --profile path while the dialog is open.
    const confirm = () => {
      registerInstallProfile({ ...opts, profileDir: custom });
      return true;
    };
    expect(await repairDefaultInstallProfile({ ...opts, confirm })).toBe(false);
    expect(list()).toMatchObject({ ok: false, profiles: [opts.profileDir, custom] });
    expect(readdirSync(dir).some((entry) => entry.endsWith(".bak"))).toBe(false);
  });

  it("rechecks sibling profiles after confirmation even when the registry bytes did not change", async () => {
    const { opts, file, list } = legacyDefaultInstall();
    const original = readFileSync(file);
    const confirm = () => {
      mkdirSync(path.join(`${opts.profileDir}-work`, "daemon"), { recursive: true });
      return true;
    };
    expect(await repairDefaultInstallProfile({ ...opts, confirm })).toBe(false);
    expect(readFileSync(file)).toEqual(original);
    expect(list().ok).toBe(false);
  });

  it("accepts Windows casing but never turns a mismatched install into a repairable record (S2.24)", async () => {
    const { opts, file, list } = legacyDefaultInstall();
    const original = JSON.parse(readFileSync(file, "utf8"));
    writeFileSync(file, JSON.stringify({ ...original, installDir: opts.installDir.toUpperCase() }));
    registerInstallProfile(opts);
    expect(await repairDefaultInstallProfile({ ...opts, confirm: () => true })).toBe(true);
    writeFileSync(file, JSON.stringify({ ...original, installDir: path.join(opts.installDir, "other") }));
    registerInstallProfile(opts);
    expect(await repairDefaultInstallProfile({ ...opts, confirm: () => true })).toBe(false);
    expect(list().ok).toBe(false);
  });

  it("keeps >64 install profiles lossless, fails closed on corrupt registry / crashed active profile, and enforces production signature policy (S2.24 / S2.28)", async () => {
    const base = makeTempDir("nex-s224-");
    const installDir = path.join(base, "install");
    const localAppData = path.join(base, "local");
    mkdirSync(installDir, { recursive: true });
    for (let i = 0; i < 66; i += 1) {
      registerInstallProfile({ installDir, profileDir: path.join(base, `profile-${i}`), localAppData });
    }
    const listed = listInstallProfilesStrict({ installDir, localAppData, fallbackProfileDir: path.join(base, "profile-0") });
    expect(listed.ok).toBe(true);
    expect(listed.profiles).toHaveLength(66);

    // Dead lock + active desiredState + persisted devices/ MUST block swap!
    const daemonModule = await import("./desktop-daemon.ts");
    const crashedDir = path.join(base, "profile-0");
    mkdirSync(path.join(crashedDir, "devices", "ws-1"), { recursive: true });
    const locks = new ProfileLockManager(crashedDir);
    await locks.submitResumeActive({ loginGeneration: 1, interactiveUserAction: true });
    expect(await hasAnyActiveProfileForInstall({ daemonModule, installDir, localAppData, fallbackProfileDir: crashedDir, platform: "linux" })).toBe(true);

    // Corrupt registry file AND invalid array entries MUST fail closed (`ok: false` and `hasAnyActiveProfileForInstall === true`)!
    const corruptBase = makeTempDir("nex-s224-corrupt-");
    const cInstall = path.join(corruptBase, "inst");
    const cLocal = path.join(corruptBase, "local");
    const cProfile = path.join(corruptBase, "p1");
    registerInstallProfile({ installDir: cInstall, profileDir: cProfile, localAppData: cLocal });
    const regDir = path.join(cLocal, "NexBotClient", "install-profiles");
    const regName = readdirSync(regDir).find((f) => f.endsWith(".json"))!;
    writeFileSync(path.join(regDir, regName), "{broken json");
    expect(listInstallProfilesStrict({ installDir: cInstall, localAppData: cLocal, fallbackProfileDir: cProfile }).ok).toBe(false);
    expect(await hasAnyActiveProfileForInstall({ daemonModule, installDir: cInstall, localAppData: cLocal, fallbackProfileDir: cProfile, platform: "linux" })).toBe(true);
    // Invalid empty/non-string entry in `profiles` array MUST ALSO fail closed!
    writeFileSync(path.join(regDir, regName), JSON.stringify({ version: 1, installDir: cInstall, profiles: [cProfile, ""] }));
    expect(listInstallProfilesStrict({ installDir: cInstall, localAppData: cLocal, fallbackProfileDir: cProfile }).ok).toBe(false);
    // Missing registry (`ENOENT`) while sibling custom profile exists on disk MUST fail closed, AND launching a second
    // GUI that calls `registerInstallProfile` MUST NOT mask the lost registry (marks `incomplete: true`, S2.24)!
    unlinkSync(path.join(regDir, regName));
    mkdirSync(path.join(corruptBase, "p1-custom", "daemon"), { recursive: true });
    expect(listInstallProfilesStrict({ installDir: cInstall, localAppData: cLocal, fallbackProfileDir: cProfile }).ok).toBe(false);
    const secondGuiProfile = path.join(corruptBase, "p1-gui2");
    registerInstallProfile({ installDir: cInstall, profileDir: secondGuiProfile, localAppData: cLocal });
    const afterReReg = listInstallProfilesStrict({ installDir: cInstall, localAppData: cLocal, fallbackProfileDir: secondGuiProfile });
    expect(afterReReg.ok).toBe(false);
    expect(await hasAnyActiveProfileForInstall({ daemonModule, installDir: cInstall, localAppData: cLocal, fallbackProfileDir: secondGuiProfile, platform: "linux" })).toBe(true);

    // Unreadable/corrupt registry lock file backdated >20s MUST NOT be deleted by age (slow/unverifiable writer protection, S2.24)!
    const lockBase = makeTempDir("nex-s224-badlock-");
    const lInstall = path.join(lockBase, "inst");
    const lLocal = path.join(lockBase, "local");
    const lProfile = path.join(lockBase, "p1");
    registerInstallProfile({ installDir: lInstall, profileDir: lProfile, localAppData: lLocal });
    const lRegDir = path.join(lLocal, "NexBotClient", "install-profiles");
    const lRegName = readdirSync(lRegDir).find((f) => f.endsWith(".json"))!;
    const badLockPath = path.join(lRegDir, `${lRegName}.lock`);
    writeFileSync(badLockPath, "{unreadable-partial-lock");
    const oldTime = new Date(Date.now() - 25_000);
    utimesSync(badLockPath, oldTime, oldTime);
    expect(() =>
      registerInstallProfile({ installDir: lInstall, profileDir: path.join(lockBase, "p2"), localAppData: lLocal, lockTimeoutMs: 80 }),
    ).toThrow(/Timed out waiting for install profile registry lock/i);
    expect(existsSync(badLockPath)).toBe(true);
    expect(readFileSync(badLockPath, "utf8")).toBe("{unreadable-partial-lock");

    // Formal Windows entry-point order (S2.24): fresh install registers profile BEFORE `verifyPackagedRuntimeBeforeImport`
    // creates `%LOCALAPPDATA%\NexBotClient\runtime\executor-...` -> registry stays clean (`ok: true`), reopen stays `ok: true`,
    // and after clean stop `hasAnyActiveProfileForInstall === false` (allowing updates & silent uninstall)!
    const winFreshBase = makeTempDir("nex-s224-win-fresh-");
    const winInstall = path.join(winFreshBase, "install");
    const winResources = path.join(winInstall, "resources");
    const winExecSrc = path.join(winResources, "client-executor");
    const winLocal = path.join(winFreshBase, "local");
    const winProfile = path.join(winFreshBase, "roaming", "NexBotClient");
    mkdirSync(path.join(winExecSrc, "client-node"), { recursive: true });
    mkdirSync(path.join(winExecSrc, "win-helper"), { recursive: true });
    mkdirSync(path.join(winExecSrc, "herdr-core"), { recursive: true });
    mkdirSync(winProfile, { recursive: true });
    writeFileSync(path.join(winExecSrc, "client-node", "desktop-daemon.js"), "export const ok = 1;\n");
    writeFileSync(path.join(winExecSrc, "client-node", "client-node.js"), "export const ok = 1;\n");
    writeFileSync(path.join(winExecSrc, "client-node", "node-schema.sql"), "-- schema\n");
    writeFileSync(path.join(winExecSrc, "package.json"), '{"type":"module"}\n');
    writeFileSync(path.join(winExecSrc, "node.exe"), "stub-node\n");
    writeFileSync(path.join(winExecSrc, "win-helper", "nexbot-win-ipc.exe"), "stub-ipc\n");
    writeFileSync(path.join(winExecSrc, "win-helper", "nexbot-win-helper.exe"), "stub-helper\n");
    writeFileSync(path.join(winExecSrc, "herdr-core", "herdr-core.exe"), "stub-hc\n");
    const winManifest = buildRuntimeManifest(winExecSrc, { appVersion: "0.9.91", platform: "win32", arch: "x64" });
    writeFileSync(path.join(winExecSrc, RUNTIME_MANIFEST_FILENAME), JSON.stringify(winManifest, null, 2));
    const winAnchor = path.join(winFreshBase, "runtime-manifest.anchor.json");
    writeFileSync(
      winAnchor,
      JSON.stringify({ version: 1, appVersion: "0.9.91", platform: "win32", arch: "x64", rootDigest: winManifest.rootDigest, signed: false }),
    );
    // 1) Register BEFORE staging runtime cache (matching `electron/nex-client-main.mjs`).
    registerInstallProfile({ installDir: winInstall, profileDir: winProfile, localAppData: winLocal });
    const stagedWin = verifyPackagedRuntimeBeforeImport({
      resourceRoot: winResources,
      installDir: winInstall,
      version: "0.9.91",
      isPackaged: true,
      anchorPath: winAnchor,
      localAppData: winLocal,
      platform: "win32",
      arch: "x64",
    });
    expect(existsSync(stagedWin.runtimeDir)).toBe(true);
    expect(readdirSync(path.join(winLocal, "NexBotClient", "runtime")).length).toBeGreaterThan(0);
    const listedWin1 = listInstallProfilesStrict({ installDir: winInstall, localAppData: winLocal, fallbackProfileDir: winProfile });
    expect(listedWin1.ok).toBe(true);
    expect(listedWin1.profiles).toContain(path.resolve(winProfile));
    // 2) Reopen calls `registerInstallProfile` again while runtime cache already exists -> still `ok: true`!
    registerInstallProfile({ installDir: winInstall, profileDir: winProfile, localAppData: winLocal });
    expect(listInstallProfilesStrict({ installDir: winInstall, localAppData: winLocal, fallbackProfileDir: winProfile }).ok).toBe(true);
    // 3) After verified stop, `hasAnyActiveProfileForInstall` returns `false` (updates & uninstall permitted)!
    const winLocks = new ProfileLockManager(winProfile, { platform: "linux" });
    const winRtLock = await winLocks.acquireRuntimeLock();
    const winStop = await winLocks.submitStopIntent({ targetState: "stopped_by_user", reason: "clean_stop" });
    await winLocks.recordCleanupProgress(winRtLock, winStop.ledger.commandSeq, { phase: "verified" });
    winRtLock.release();
    expect(
      await hasAnyActiveProfileForInstall({
        daemonModule,
        installDir: winInstall,
        localAppData: winLocal,
        fallbackProfileDir: winProfile,
        platform: "linux",
      }),
    ).toBe(false);

    // S2.28: packaged signed anchor ALWAYS requires signatures EVEN IF `allowUnsignedDev: true`!
    expect(resolveRequireCodeSignature({ isPackaged: true, fixtureMode: false, manifestSigned: true, winIpcHelper: "", platform: "win32", allowUnsignedDev: true })).toBe(true);
    expect(() =>
      resolveRequireCodeSignature({ isPackaged: true, fixtureMode: false, manifestSigned: false, winIpcHelper: path.join(base, "missing-helper.exe"), platform: "win32", allowUnsignedDev: false }),
    ).toThrow(/签名/);
    expect(probeSelfCodeSignature({ winIpcHelper: path.join(base, "missing-helper.exe"), exePath: process.execPath, platform: "win32" }).ok).toBe(false);
  });

  it("verifies ASAR-anchored runtime-manifest-verify.mjs directly, rejects rootDigest tampering and symlinked $INSTDIR overlap (S2.25)", () => {
    const base = makeTempDir("nex-s225-mjs-");
    const installDir = path.join(base, "install");
    const resourceRoot = path.join(installDir, "resources");
    const sourceDir = path.join(resourceRoot, "client-executor");
    mkdirSync(path.join(sourceDir, "client-node"), { recursive: true });
    writeFileSync(path.join(sourceDir, "client-node", "desktop-daemon.js"), "export const ok = 1;\n");
    writeFileSync(path.join(sourceDir, "client-node", "client-node.js"), "export const ok = 1;\n");
    writeFileSync(path.join(sourceDir, "client-node", "node-schema.sql"), "-- schema\n");
    writeFileSync(path.join(sourceDir, "package.json"), '{"type":"module"}\n');

    const manifest = buildRuntimeManifest(sourceDir, { appVersion: "0.9.90", platform: "linux", arch: "x64" });
    writeFileSync(path.join(sourceDir, RUNTIME_MANIFEST_FILENAME), JSON.stringify(manifest, null, 2));

    const anchorPath = path.join(base, "runtime-manifest.anchor.json");
    writeFileSync(anchorPath, JSON.stringify({ version: 1, appVersion: "0.9.90", platform: "linux", arch: "x64", rootDigest: manifest.rootDigest, signed: true }));
    expect(loadTrustedRuntimeAnchor(anchorPath)).toMatchObject({ ok: true, anchor: { rootDigest: manifest.rootDigest, signed: true } });

    // Valid packaged verification against ASAR anchor succeeds.
    const verified = verifyPackagedRuntimeBeforeImport({
      resourceRoot,
      installDir,
      version: "0.9.90",
      isPackaged: true,
      anchorPath,
      platform: "linux",
      arch: "x64",
    });
    expect(verified.rootDigest).toBe(manifest.rootDigest);
    expect(verified.manifestSigned).toBe(true);

    // Replacing external manifest + file with a self-consistent DIFFERENT rootDigest MUST fail against ASAR anchor!
    writeFileSync(path.join(sourceDir, "client-node", "desktop-daemon.js"), "export const ok = 2;\n");
    const forged = buildRuntimeManifest(sourceDir, { appVersion: "0.9.90", platform: "linux", arch: "x64" });
    writeFileSync(path.join(sourceDir, RUNTIME_MANIFEST_FILENAME), JSON.stringify(forged, null, 2));
    expect(() =>
      verifyPackagedRuntimeBeforeImport({
        resourceRoot,
        installDir,
        version: "0.9.90",
        isPackaged: true,
        anchorPath,
        platform: "linux",
        arch: "x64",
      }),
    ).toThrow(/anchor|校验失败/i);

    // Restore valid source & test staging symlink/junction alias pointing back into installDir -> MUST refuse!
    writeFileSync(path.join(sourceDir, "client-node", "desktop-daemon.js"), "export const ok = 1;\n");
    writeFileSync(path.join(sourceDir, RUNTIME_MANIFEST_FILENAME), JSON.stringify(manifest, null, 2));
    const aliasDir = path.join(base, "alias-to-install");
    let linkMade = false;
    try {
      symlinkSync(installDir, aliasDir, process.platform === "win32" ? "junction" : "dir");
      linkMade = true;
    } catch (err) {
      const code = (err as NodeJS.ErrnoException)?.code;
      if (code !== "EPERM" && code !== "EACCES") throw err;
    }
    if (linkMade) {
      expect(() =>
        stageRuntimeAtomicallyTrusted(sourceDir, path.join(aliasDir, "nested-runtime"), {
          installDir,
          expectedRootDigest: manifest.rootDigest,
          expectedPlatform: "linux",
          expectedArch: "x64",
        }),
      ).toThrow(/overlapping/i);
    }

    // Valid stage outside installDir succeeds and reuses verified cache!
    const externalTarget = path.join(base, "external-stage", "exec");
    const firstStage = stageRuntimeAtomicallyTrusted(sourceDir, externalTarget, {
      installDir,
      expectedRootDigest: manifest.rootDigest,
      expectedPlatform: "linux",
      expectedArch: "x64",
    });
    expect(firstStage.reused).toBe(false);
    const secondStage = stageRuntimeAtomicallyTrusted(sourceDir, externalTarget, {
      installDir,
      expectedRootDigest: manifest.rootDigest,
      expectedPlatform: "linux",
      expectedArch: "x64",
    });
    expect(secondStage.reused).toBe(true);
    expect(verifyRuntimeDirectoryTrusted(externalTarget, { expectedRootDigest: manifest.rootDigest, expectedPlatform: "linux", expectedArch: "x64" }).ok).toBe(true);
  });

  it("refuses symlinked profileDir root BEFORE creating daemon/ or devices/ in external target (S2.32)", async (ctx) => {
    const sentinelDir = makeTempDir("nex-s232-root-sentinel-");
    const extRootTarget = path.join(sentinelDir, "ext-root");
    mkdirSync(extRootTarget, { recursive: true });
    const rootLinkParent = makeTempDir("nex-s232-root-");
    const linkedProfileRoot = path.join(rootLinkParent, "linked-profile");
    try {
      symlinkSync(extRootTarget, linkedProfileRoot, process.platform === "win32" ? "junction" : "dir");
    } catch (err) {
      const code = (err as NodeJS.ErrnoException)?.code;
      if (code === "EPERM" || code === "EACCES") {
        ctx.skip();
        return;
      }
      throw err;
    }
    const modeBefore = statSync(extRootTarget).mode;
    // Standalone CLI endpoint preparation MUST reject symlinked `profileDir` BEFORE creating `daemon/` or chmodding (S2.32)!
    expect(() => prepareDaemonIpcEndpoint({ profileDir: linkedProfileRoot, platform: "linux" })).toThrow(/symlink/i);
    expect(readdirSync(extRootTarget)).toEqual([]);
    if (process.platform !== "win32") {
      expect(statSync(extRootTarget).mode).toBe(modeBefore);
    }
    const rootDaemon = new NexBotDesktopDaemon({
      profileDir: linkedProfileRoot,
      fixtureMode: true,
      safeStorage: createAesKeySafeStorage(randomBytes(32)),
      ipcEndpoint: makeTestIpcEndpoint(rootLinkParent, "s232-root"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    await expect(rootDaemon.start()).rejects.toThrow(/symlink/i);
    expect(readdirSync(extRootTarget)).toEqual([]);
  });

  for (const [label, relTarget, sentinelText] of [
    ["device-secrets.db", "device-secrets.db", "SENTINEL-SECRETS-DO-NOT-TOUCH"],
    ["node.db", path.join("node", "node.db"), "SENTINEL-NODE-DO-NOT-TOUCH"],
    ["cli-agents.db", path.join("node", "cli-agents.db"), "SENTINEL-CLI-DO-NOT-TOUCH"],
  ] as const) {
    it(`refuses symlinked ${label} even with valid binding.bin without touching external sentinel (S2.32)`, async (ctx) => {
      const sentinelDir = makeTempDir(`nex-s232-sent-${label}-`);
      const sentinel = path.join(sentinelDir, `ext-${label}`);
      writeFileSync(sentinel, sentinelText);

      const profileDir = makeTempDir(`nex-s232-${label}-`);
      const safeStorage = createAesKeySafeStorage(randomBytes(32));
      const { createHash } = await import("node:crypto");
      const wsHash = createHash("sha256").update(JSON.stringify(["http://127.0.0.1:9999", "c1", "workspace", "ws-1"])).digest("hex");
      const folder = path.join(profileDir, "devices", wsHash);
      mkdirSync(path.join(folder, "node"), { recursive: true });
      writeFileSync(
        path.join(folder, "binding.bin"),
        safeStorage.encryptString(JSON.stringify({
          deviceId: "dev-s232",
          token: "dt-s232",
          origin: "http://127.0.0.1:9999",
          sessionId: "s1",
          workspaceCoreId: "ws-1",
          credentialId: "cred-s232",
        })),
      );
      writeFileSync(path.join(folder, "key.bin"), safeStorage.encryptString(JSON.stringify(randomBytes(32).toString("base64"))));

      const linkPath = path.join(folder, relTarget);
      try {
        symlinkSync(sentinel, linkPath);
      } catch (err) {
        const code = (err as NodeJS.ErrnoException)?.code;
        if (code === "EPERM" || code === "EACCES") {
          ctx.skip();
          return;
        }
        throw err;
      }

      let nodeCreated = 0;
      const endpoint = makeTestIpcEndpoint(profileDir, `s232-${label}`);
      const daemon = new NexBotDesktopDaemon({
        profileDir,
        fixtureMode: true,
        safeStorage,
        ipcEndpoint: endpoint,
        ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
        inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
        request: async (_origin, route) => {
          if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
          if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [{ id: "dev-s232", status: "bound", credential_id: "cred-s232" }] };
          return { ok: true };
        },
        createNode: () => {
          nodeCreated += 1;
          return makeTestDeviceNode();
        },
        tickIntervalMs: 60_000,
      });
      cleanups.push(() => daemon.releaseAndClose());
      await daemon.start();
      const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
      cleanups.push(() => cli.close());
      await cli.connect();
      await cli.call("set_session", {
        interactive: true,
        isNewLogin: true,
        session: { origin: "http://127.0.0.1:9999", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
      });
      await waitUntil(async () => {
        const st = (await cli.call("get_state")) as { status?: string };
        return typeof st.status === "string" && /symlink|符号链接|校验失败/i.test(st.status);
      }, 3_000, `s232 symlink reject (${label})`);
      expect(nodeCreated).toBe(0);
      expect(readFileSync(sentinel, "utf8")).toBe(sentinelText);
    });
  }

  it("preserves >200 unconfirmed gone-request IDs without truncation, observes write failures, and prunes only after markSynced (S2.35)", async () => {
    const dir = makeTempDir("nex-s235-gone-");
    const bridge = new CliAgentBridge({
      dir,
      claudeDirs: [path.join(dir, "claude")],
      codexHomes: [path.join(dir, "codex")],
      zcodeHomes: [path.join(dir, "zcode")],
      agyDir: path.join(dir, "agy"),
      homedir: dir,
      resolveCli: async () => null,
      pluginDir: null,
      housekeeping: false,
      sweepHerdrCores: false,
    });
    cleanups.push(() => bridge.detach());
    bridge.setScope("https://core.example.com", "ws-235", { deviceId: "dev-235" });

    // 1. Trigger REAL `closePendingApprovalsGone()` with 205 open approval IDs via `screens` + verify ZERO truncation!
    const goneFile = path.join(dir, "gone-requests.json");
    const allIds = Array.from({ length: 205 }, (_, i) => `req-gone-${i + 1}`);
    const screens = (bridge as unknown as { screens: { resolveAllAsGoneIds: () => string[] } }).screens;
    const origResolve = screens.resolveAllAsGoneIds.bind(screens);
    screens.resolveAllAsGoneIds = () => allIds;
    expect(bridge.closePendingApprovalsGone()).toBe(205);
    screens.resolveAllAsGoneIds = origResolve;
    const scopeKey = bridge.getScopeKey();
    const persisted = JSON.parse(readFileSync(goneFile, "utf8")) as Record<string, string[]>;
    expect(persisted[scopeKey]).toHaveLength(205);
    expect(persisted[scopeKey]![0]).toBe("req-gone-1");
    expect(persisted[scopeKey]![204]).toBe("req-gone-205");

    // 2. Link with sendJson returning false -> all 205 IDs stay persisted!
    bridge.link({ json: () => false, binary: () => false }, { syncRoundId: "round-fail" });
    expect(existsSync(goneFile)).toBe(true);
    bridge.unlink();

    // 3. Link with sendJson returning true, drop BEFORE markSynced -> all 205 IDs stay persisted!
    const sentRound2: Array<{ type: string; id?: string; by?: string }> = [];
    bridge.link(
      {
        json: (m) => { sentRound2.push(m as { type: string; id?: string; by?: string }); return true; },
        binary: () => true,
      },
      { syncRoundId: "round-drop" },
    );
    expect(sentRound2.filter((m) => m.type === "cli.request.resolved" && m.by === "gone")).toHaveLength(205);
    expect(existsSync(goneFile)).toBe(true);
    bridge.unlink();

    // 4. Reconnect -> replays all 205, then Core confirms `markSynced("round-ok")` -> file is pruned!
    const sentRound3: Array<{ type: string; id?: string; by?: string }> = [];
    bridge.link(
      {
        json: (m) => { sentRound3.push(m as { type: string; id?: string; by?: string }); return true; },
        binary: () => true,
      },
      { syncRoundId: "round-ok" },
    );
    expect(sentRound3.filter((m) => m.type === "cli.request.resolved" && m.by === "gone")).toHaveLength(205);
    bridge.markSynced("round-ok");
    expect(existsSync(goneFile)).toBe(false);

    // 5. Write failure when `gone-requests.json` is an existing directory: error is observable, SQLite fallback
    //    persists IDs across ACTUAL bridge close + rebuild, recovers `gone-requests.json`, and prunes ONLY on Core `markSynced` (S2.35)!
    bridge.unlink();
    mkdirSync(goneFile, { recursive: true });
    screens.resolveAllAsGoneIds = () => ["req-cross-1", "req-cross-2"];
    expect(bridge.closePendingApprovalsGone()).toBe(2);
    screens.resolveAllAsGoneIds = origResolve;
    expect(bridge.goneRequestPersistError).not.toBeNull();
    expect(bridge.hasUnpersistedGoneRequests()).toBe(false);
    // Destroy Bridge #1 completely!
    await bridge.detach();
    expect(await bridge.waitForClosed(5_000)).toBe(true);
    // Remove blocking directory to simulate disk recovery before rebuilding Bridge #2.
    rmSync(goneFile, { recursive: true, force: true });

    const bridge2 = new CliAgentBridge({
      dir,
      claudeDirs: [path.join(dir, "claude")],
      codexHomes: [path.join(dir, "codex")],
      zcodeHomes: [path.join(dir, "zcode")],
      agyDir: path.join(dir, "agy"),
      homedir: dir,
      resolveCli: async () => null,
      pluginDir: null,
      housekeeping: false,
      sweepHerdrCores: false,
    });
    cleanups.push(() => bridge2.detach());
    bridge2.setScope("https://core.example.com", "ws-235", { deviceId: "dev-235" });
    const sentRebuilt: Array<{ type: string; id?: string; by?: string }> = [];
    bridge2.link(
      {
        json: (m) => { sentRebuilt.push(m as { type: string; id?: string; by?: string }); return true; },
        binary: () => true,
      },
      { syncRoundId: "round-rebuilt-1" },
    );
    expect(sentRebuilt.filter((m) => m.type === "cli.request.resolved" && m.by === "gone").map((m) => m.id).sort()).toEqual([
      "req-cross-1",
      "req-cross-2",
    ]);
    // Disk healed; confirm with markSynced -> BOTH SQLite and gone-requests.json pruned!
    bridge2.markSynced("round-rebuilt-1");
    expect(existsSync(goneFile)).toBe(false);
    await bridge2.detach();
    expect(await bridge2.waitForClosed(5_000)).toBe(true);

    // Bridge #3 after markSynced replays ZERO entries!
    const bridge3 = new CliAgentBridge({
      dir,
      claudeDirs: [path.join(dir, "claude")],
      codexHomes: [path.join(dir, "codex")],
      zcodeHomes: [path.join(dir, "zcode")],
      agyDir: path.join(dir, "agy"),
      homedir: dir,
      resolveCli: async () => null,
      pluginDir: null,
      housekeeping: false,
      sweepHerdrCores: false,
    });
    cleanups.push(() => bridge3.detach());
    bridge3.setScope("https://core.example.com", "ws-235", { deviceId: "dev-235" });
    const sentAfterPrune: Array<{ type: string; id?: string; by?: string }> = [];
    bridge3.link(
      {
        json: (m) => { sentAfterPrune.push(m as { type: string; id?: string; by?: string }); return true; },
        binary: () => true,
      },
      { syncRoundId: "round-rebuilt-2" },
    );
    expect(sentAfterPrune.filter((m) => m.type === "cli.request.resolved" && m.by === "gone")).toHaveLength(0);

    // 6. If BOTH `gone-requests.json` AND SQLite are unavailable during close, `hasUnpersistedGoneRequests()` is TRUE (S2.35)!
    await bridge3.detach();
    expect(await bridge3.waitForClosed(5_000)).toBe(true);
    mkdirSync(goneFile, { recursive: true });
    const screens3 = (bridge3 as unknown as { screens: { resolveAllAsGoneIds: () => string[] } }).screens;
    screens3.resolveAllAsGoneIds = () => ["req-both-failed"];
    expect(bridge3.closePendingApprovalsGone()).toBe(1);
    expect(bridge3.hasUnpersistedGoneRequests()).toBe(true);
  });

  it("prefers valid v1 daemon/session.bin over stale connection.bin (S2.17)", async () => {
    const dualDir = makeTempDir("nex-s217-dual-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    mkdirSync(path.join(dualDir, "daemon"), { recursive: true });
    writeFileSync(
      path.join(dualDir, "connection.bin"),
      safeStorage.encryptString(JSON.stringify({
        origin: "https://core.example.com",
        name: "Old",
        token: "tok-legacy",
        coreId: "c-old",
        sessionId: "sess-legacy",
        expiresAt: Date.now() + 3_600_000,
      })),
    );
    writeFileSync(
      path.join(dualDir, "daemon", "session.bin"),
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        origin: "https://core.example.com",
        name: "AuthPC",
        token: "tok-auth",
        coreId: "c-auth",
        sessionId: "sess-auth",
        expiresAt: Date.now() + 3_600_000,
        loginGeneration: 3,
        tokenVersion: 2,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const dualDaemon = new NexBotDesktopDaemon({
      profileDir: dualDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(dualDir, "s217-dual"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "sess-auth", coreId: "c-auth", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-auth" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-auth", token: "dt-auth", credentialId: "cred-auth" };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => dualDaemon.releaseAndClose());
    await dualDaemon.start();
    const dualSnap = dualDaemon.getSessionSnapshot();
    expect(dualSnap.state).toBe("active");
    expect(dualSnap.sessionId).toBe("sess-auth");
    expect(dualSnap.hasAuthoritativeSessionFile).toBe(true);
    expect(dualSnap.authoritativeSessionStatus).toBe("present");
  });

  it("keeps v1 session.bin-only profile stopped on autoRelaunch and restores via interactive resume_active with exact commandSeq (S2.17 / S2.16)", async () => {
    const singleDir = makeTempDir("nex-s217-single-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    mkdirSync(path.join(singleDir, "daemon"), { recursive: true });
    writeFileSync(
      path.join(singleDir, "daemon", "session.bin"),
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        origin: "https://core.example.com",
        name: "SinglePC",
        token: "tok-single",
        coreId: "c-single",
        sessionId: "sess-only",
        expiresAt: Date.now() + 3_600_000,
        loginGeneration: 1,
        tokenVersion: 1,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const locks = new ProfileLockManager(singleDir);
    const stopped = await locks.submitStopIntent({ targetState: "stopped_by_user", reason: "user_stop" });
    const rt = await locks.acquireRuntimeLock();
    await locks.recordCleanupProgress(rt, stopped.ledger.commandSeq, { phase: "verified", pendingCleanup: [], unverifiedTargets: [] });
    rt.release();

    const autoDaemon = new NexBotDesktopDaemon({
      profileDir: singleDir,
      safeStorage,
      autoRelaunch: true,
      ipcEndpoint: makeTestIpcEndpoint(singleDir, "s217-auto"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    const autoStart = await autoDaemon.start();
    expect(autoStart.mode).toBe("stopped");

    const interactiveEndpoint = makeTestIpcEndpoint(singleDir, "s217-inter");
    const interactiveDaemon = new NexBotDesktopDaemon({
      profileDir: singleDir,
      safeStorage,
      autoRelaunch: false,
      ipcEndpoint: interactiveEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "sess-only", coreId: "c-single", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-single" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-single", token: "dt-single", credentialId: "cred-single" };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => interactiveDaemon.releaseAndClose());
    await interactiveDaemon.start();
    const cli = new DaemonIpcClient({ endpoint: interactiveEndpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    const snapStopped = (await cli.call("get_session_snapshot")) as {
      state: string;
      hasAuthoritativeSessionFile?: boolean;
      authoritativeSessionStatus?: string;
      hasPersistedSession?: boolean;
    };
    expect(snapStopped.state).toBe("stopped");
    expect(snapStopped.hasAuthoritativeSessionFile).toBe(true);
    expect(snapStopped.authoritativeSessionStatus).toBe("present");
    expect(snapStopped.hasPersistedSession).toBe(true);

    // Omitting `expectedCommandSeq` while stopped MUST be rejected (`missing_expected_command_seq`, S2.16)!
    const noSeq = (await cli.call("resume_active", { interactive: true })) as { resumed: boolean; reason?: string };
    expect(noSeq.resumed).toBe(false);
    expect(noSeq.reason).toBe("missing_expected_command_seq");

    const resumed = (await cli.call("resume_active", {
      interactive: true,
      expectedCommandSeq: stopped.ledger.commandSeq,
    })) as { resumed: boolean; session: { state: string; sessionId?: string } };
    expect(resumed.resumed).toBe(true);
    expect(resumed.session.state).toBe("active");
    expect(resumed.session.sessionId).toBe("sess-only");
  });

  it("blocks late A invalidation & conditional stop_all from touching newly logged-in Account B (S2.09 / S2.21)", async () => {
    const profileDir = makeTempDir("nex-s209-switch-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let closeAStarted!: () => void;
    const closeAStartedPromise = new Promise<void>((r) => { closeAStarted = r; });
    let releaseCloseA!: () => void;
    const closeAGate = new Promise<void>((r) => { releaseCloseA = r; });
    let nodeIdx = 0;
    let rejectA = false;

    const endpoint = makeTestIpcEndpoint(profileDir, "s209-sw");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route, body) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          if (tok === "tok-A") {
            if (rejectA) throw Object.assign(new Error("Unauthorized"), { status: 401 });
            return { authenticated: true, sessionId: "sess-A", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
          }
          return { authenticated: true, sessionId: "sess-B", coreId: "core-B", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") return { sync: { coreId: "ws-shared" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-ab", token: "dt-ab", credentialId: "cred-ab" };
        return { ok: true };
      },
      createNode: () => {
        nodeIdx += 1;
        return makeTestDeviceNode(
          nodeIdx === 1
            ? {
                closeImpl: async () => {
                  closeAStarted();
                  await closeAGate;
                },
              }
            : {},
        );
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();

    // 1. Log in as A.
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-A", coreId: "core-A", sessionId: "sess-A", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-ab", 3_000, "s209 A bound");
    const snapA = daemon.getSessionSnapshot();

    // 2. A's check_session_auth gets 401 and pauses inside A's runtime close; meanwhile B takes over via set_session!
    //    Await B's accepted reply AND confirm B is active BEFORE releasing A's close latch (R4.02)!
    rejectA = true;
    const checkAPromise = cli.call("check_session_auth", { loginGeneration: snapA.loginGeneration, tokenVersion: snapA.tokenVersion });
    await closeAStartedPromise;
    let switchBRes!: { accepted: boolean; session?: { sessionId?: string } };
    try {
      switchBRes = (await cli.call("set_session", {
        interactive: true,
        isNewLogin: true,
        session: { origin: "https://core.example.com", name: "PC", token: "tok-B", coreId: "core-B", sessionId: "sess-B", expiresAt: Date.now() + 3_600_000 },
      })) as { accepted: boolean; session?: { sessionId?: string } };
      expect(switchBRes.accepted).toBe(true);
      expect(daemon.getSessionSnapshot().sessionId).toBe("sess-B");
    } finally {
      releaseCloseA();
    }
    const checkARes = (await checkAPromise) as { action: string; session?: { sessionId?: string } };
    expect(checkARes.action).toBe("use_newer_token");
    expect(checkARes.session?.sessionId).toBe("sess-B");

    // 3. Stale conditional `stop_all` targeting A's identity MUST skip cleanly, leaving B active, `session.bin` belonging
    //    to B (decrypted!), and `commandSeq` unchanged (S2.09 / R4.02)!
    const seqBeforeStaleStop = daemon.locks.readDesiredState().commandSeq;
    const staleStop = (await cli.call("stop_all", {
      clearSession: true,
      expectedIdentity: {
        origin: "https://core.example.com",
        coreId: "core-A",
        sessionId: "sess-A",
        loginGeneration: snapA.loginGeneration,
        tokenVersion: snapA.tokenVersion,
        expectedCommandSeq: seqBeforeStaleStop,
      },
    })) as { skipped?: boolean; reason?: string; verified: boolean };
    expect(staleStop.skipped).toBe(true);
    expect(staleStop.reason).toBe("session_mismatch");
    expect(daemon.getSessionSnapshot().state).toBe("active");
    expect(daemon.getSessionSnapshot().sessionId).toBe("sess-B");
    expect(daemon.locks.readDesiredState().commandSeq).toBe(seqBeforeStaleStop);
    const decryptedB = JSON.parse(safeStorage.decryptString(readFileSync(path.join(profileDir, "daemon", "session.bin")))) as {
      sessionId?: string;
      token?: string;
    };
    expect(decryptedB.sessionId).toBe("sess-B");
    expect(decryptedB.token).toBe("tok-B");

    // 4. Same-generation V1 -> V2 token rotation: stale V1 conditional `stop_all` (online AND offline control.lock)
    //    MUST skip and preserve V2 active & `session.bin` (S2.09 / S2.21)!
    const snapB1 = daemon.getSessionSnapshot();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: false,
      expectedCommandSeq: daemon.locks.readDesiredState().commandSeq,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-B-v2", coreId: "core-B", sessionId: "sess-B", expiresAt: Date.now() + 7_200_000 },
    });
    const snapB2 = daemon.getSessionSnapshot();
    expect(snapB2.loginGeneration).toBe(snapB1.loginGeneration);
    expect(snapB2.tokenVersion).toBe(snapB1.tokenVersion + 1);
    const seqB2 = daemon.locks.readDesiredState().commandSeq;
    const staleV1OnlineStop = (await cli.call("stop_all", {
      clearSession: true,
      expectedIdentity: {
        origin: "https://core.example.com",
        coreId: "core-B",
        sessionId: "sess-B",
        loginGeneration: snapB1.loginGeneration,
        tokenVersion: snapB1.tokenVersion,
      },
    })) as { skipped?: boolean; reason?: string };
    expect(staleV1OnlineStop.skipped).toBe(true);
    expect(staleV1OnlineStop.reason).toBe("session_mismatch");
    expect(daemon.getSessionSnapshot().token).toBe("tok-B-v2");
    expect(daemon.locks.readDesiredState().commandSeq).toBe(seqB2);
    const staleV1OfflineStop = await daemon.locks.submitStopIntent({
      targetState: "stopped_by_user",
      maxLoginGeneration: snapB1.loginGeneration,
      maxTokenVersion: snapB1.tokenVersion,
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-B",
        sessionId: "sess-B",
        loginGeneration: snapB1.loginGeneration,
        tokenVersion: snapB1.tokenVersion,
      },
      reason: "stale_v1_offline",
    });
    expect(staleV1OfflineStop.skipped).toBe(true);
    expect(staleV1OfflineStop.stage).toBe("skipped_session_mismatch");
    expect(daemon.locks.readDesiredState().desiredState).toBe("active");
    expect(daemon.locks.readDesiredState().commandSeq).toBe(seqB2);

    // 5. Lock-wait race (S2.09): A pre-reads gen=1, B holds `control.lock` and commits gen=2, A waits on `control.lock`
    //    and acquires it after B -> A's conditional stop MUST skip without touching B's ledger or session.bin!
    const lockRaceDir = makeTempDir("nex-s209-lockrace-");
    const lockRaceMgr = new ProfileLockManager(lockRaceDir);
    await lockRaceMgr.submitResumeActive({ loginGeneration: 1, tokenVersion: 1, interactiveUserAction: true });
    const preReadA = lockRaceMgr.readDesiredState();
    let bEnteredLock!: () => void;
    const bEnteredPromise = new Promise<void>((r) => { bEnteredLock = r; });
    let releaseBLock!: () => void;
    const bLockGate = new Promise<void>((r) => { releaseBLock = r; });
    const bCommitTask = lockRaceMgr.withControlLock(async () => {
      bEnteredLock();
      await bLockGate;
      const cur = lockRaceMgr.readDesiredState();
      writeFileSync(
        lockRaceMgr.desiredStatePath,
        `${JSON.stringify({ ...cur, desiredState: "active", commandSeq: cur.commandSeq + 1, loginGeneration: 2, tokenVersion: 1, cleanupCompletedSeq: cur.commandSeq + 1 }, null, 2)}\n`,
      );
    });
    await bEnteredPromise;
    let aStopSettled = false;
    const aWaitingStop = lockRaceMgr.submitStopIntent({
      targetState: "stopped_by_user",
      maxLoginGeneration: preReadA.loginGeneration,
      maxTokenVersion: preReadA.tokenVersion ?? 1,
      expectedCommandSeq: preReadA.commandSeq,
      reason: "stale_a_after_preread",
    });
    void aWaitingStop.then(() => { aStopSettled = true; }, () => { aStopSettled = true; });
    await new Promise((r) => setTimeout(r, 50));
    expect(aStopSettled).toBe(false);
    releaseBLock();
    await bCommitTask;
    const aStopRes = await aWaitingStop;
    expect(aStopRes.skipped).toBe(true);
    expect(aStopRes.stage).toBe("skipped_session_mismatch");
    const afterRaceLedger = lockRaceMgr.readDesiredState();
    expect(afterRaceLedger.desiredState).toBe("active");
    expect(afterRaceLedger.loginGeneration).toBe(2);
    expect(afterRaceLedger.commandSeq).toBe(preReadA.commandSeq + 1);

    // 6. Runtime-lock `clearSessionTarget` protection (S2.21): `runCleanupOnly` MUST NOT delete a V2 `session.bin`
    //    when ledger carries a stale V1 `clearSessionTarget`!
    const v2ClearDir = makeTempDir("nex-s221-v2clear-");
    mkdirSync(path.join(v2ClearDir, "daemon"), { recursive: true });
    writeFileSync(
      path.join(v2ClearDir, "daemon", "session.bin"),
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        loginGeneration: 1,
        tokenVersion: 2,
        sessionId: "sess-V2",
        coreId: "core-V2",
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-V2-keep",
        expiresAt: Date.now() + 3_600_000,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const v2Locks = new ProfileLockManager(v2ClearDir);
    await v2Locks.submitStopIntent({
      targetState: "stopped_by_user",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-V2",
        sessionId: "sess-V2",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "v1_clear_vs_v2_session",
    });
    const v2Daemon = new NexBotDesktopDaemon({
      profileDir: v2ClearDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(v2ClearDir, "s221-v2"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => v2Daemon.releaseAndClose());
    await v2Daemon.start();
    expect(existsSync(path.join(v2ClearDir, "daemon", "session.bin"))).toBe(true);
    const keptV2 = JSON.parse(safeStorage.decryptString(readFileSync(path.join(v2ClearDir, "daemon", "session.bin")))) as { token?: string; tokenVersion?: number };
    expect(keptV2.token).toBe("tok-V2-keep");
    expect(keptV2.tokenVersion).toBe(2);
  });

  it("preserves active V2 runtime and session across real refreshSessionIfNeeded gate pause, recordActiveScope failure, and cold-start stale conditional stop, while allowing subsequent unconditional stop (S2.09)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const daemonModule = await import("./desktop-daemon.ts");

    // 1. Pause REAL `refreshSessionIfNeeded(true)` RIGHT after V2 is persisted to `session.bin` & memory
    //    while `desired-state.json` is still at V1 (`tokenVersion: 1`)!
    const profileDir = makeTempDir("nex-s209-real-refresh-");
    let currentNode: ReturnType<typeof makeTestDeviceNode> | null = null;
    let refreshCount = 0;
    const ep = makeTestIpcEndpoint(profileDir, "s209-ref");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: ep,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "sess-rot", coreId: "core-rot", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-rot" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-rot", token: "dt-rot", credentialId: "cred-rot" };
        if (route === "/api/auth/refresh") {
          refreshCount += 1;
          return {
            token: `tok-v${refreshCount + 1}`,
            sessionId: "sess-rot",
            coreId: "core-rot",
            expiresAt: Date.now() + 7_200_000 + refreshCount * 60_000,
          };
        }
        return { ok: true };
      },
      createNode: () => {
        currentNode = makeTestDeviceNode();
        return currentNode;
      },
      desiredStatePollMs: 40,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint: ep, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-v1", coreId: "core-rot", sessionId: "sess-rot", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemon.publicState().deviceId === "dev-rot", 3_000, "s209-ref bind");
    const snapV1 = daemon.getSessionSnapshot();
    const seqV1 = daemon.locks.readDesiredState().commandSeq;
    expect(snapV1.tokenVersion).toBe(1);

    // Intercept `recordActiveScope` inside REAL `refreshSessionIfNeeded(true)` AFTER `session.bin` V2 is persisted!
    let recordEntered!: () => void;
    const recordEnteredPromise = new Promise<void>((r) => { recordEntered = r; });
    let releaseRecord!: () => void;
    const recordGate = new Promise<void>((r) => { releaseRecord = r; });
    const origRecordActiveScope = daemon.locks.recordActiveScope.bind(daemon.locks);
    let pauseOnce = true;
    daemon.locks.recordActiveScope = (async (lock, input) => {
      if (pauseOnce) {
        pauseOnce = false;
        recordEntered();
        await recordGate;
      }
      return origRecordActiveScope(lock, input);
    }) as typeof daemon.locks.recordActiveScope;

    // Submit a V1 offline conditional stop while `refreshSessionIfNeeded` is paused between V2 persist and ledger update!
    let offlineCtrlRes!: { skipped?: boolean; stage: string; verified: boolean };
    let browserStorageCleared = false;
    try {
      const refreshTask = daemon.refreshSessionIfNeeded(true);
      await recordEnteredPromise;
      // Confirm exact window: disk `session.bin` is ALREADY V2 while `desired-state.json` is STILL V1!
      const diskMidRefresh = JSON.parse(safeStorage.decryptString(readFileSync(path.join(profileDir, "daemon", "session.bin")))) as { tokenVersion?: number; token?: string };
      expect(diskMidRefresh.tokenVersion).toBe(2);
      expect(diskMidRefresh.token).toBe("tok-v2");
      expect(daemon.locks.readDesiredState().tokenVersion).toBe(1);

      const offlineCtrl = new ClientDaemonController({
        daemonModule,
        profileDir,
        runtime: { runtimeDir: profileDir, nodePath: process.execPath, daemonScript: "" },
        fixtureMode: true,
        platform: "linux",
        endpoint: makeTestIpcEndpoint(profileDir, "s209-dead-ipc"),
      });
      cleanups.push(() => offlineCtrl.detach());
      offlineCtrlRes = await offlineCtrl.stopAllAndVerify(3_000, {
        clearSession: true,
        expectedIdentity: {
          origin: "https://core.example.com",
          coreId: "core-rot",
          sessionId: "sess-rot",
          loginGeneration: snapV1.loginGeneration,
          tokenVersion: snapV1.tokenVersion,
          expectedCommandSeq: seqV1,
        },
      });
      if (!offlineCtrlRes.skipped && offlineCtrlRes.verified) {
        browserStorageCleared = true;
      }
      releaseRecord();
      await refreshTask;
    } finally {
      daemon.locks.recordActiveScope = origRecordActiveScope;
      releaseRecord();
    }
    expect(offlineCtrlRes.skipped).toBe(true);
    expect(offlineCtrlRes.stage).toBe("skipped_session_mismatch");
    expect(browserStorageCleared).toBe(false);
    expect(currentNode!.stopAllCalls).toBe(0);
    expect(daemon.canAcceptNewWork()).toBe(true);
    expect(daemon.getSessionSnapshot().state).toBe("active");
    expect(daemon.getSessionSnapshot().token).toBe("tok-v2");
    expect(daemon.getSessionSnapshot().tokenVersion).toBe(2);
    expect(daemon.locks.readDesiredState().desiredState).toBe("active");
    expect(daemon.locks.readDesiredState().tokenVersion).toBe(2);

    // 2. `recordActiveScope` write failure branch: ledger stays at V2 while real refresh persists V3!
    //    Submitting a stale V2 offline conditional stop MUST STILL be cancelled without stopping V3!
    const snapV2 = daemon.getSessionSnapshot();
    const seqV2 = daemon.locks.readDesiredState().commandSeq;
    daemon.locks.recordActiveScope = (async () => {
      throw new DaemonLockError("io", "Simulated control.lock write failure during rotation");
    }) as typeof daemon.locks.recordActiveScope;
    try {
      await daemon.refreshSessionIfNeeded(true);
    } finally {
      daemon.locks.recordActiveScope = origRecordActiveScope;
    }
    expect(daemon.getSessionSnapshot().token).toBe("tok-v3");
    expect(daemon.getSessionSnapshot().tokenVersion).toBe(3);
    // Ledger still shows tokenVersion=2 because `recordActiveScope` failed!
    expect(daemon.locks.readDesiredState().tokenVersion).toBe(2);

    const v2OfflineStop = await daemon.locks.submitStopIntent({
      targetState: "stopped_by_user",
      maxLoginGeneration: snapV2.loginGeneration,
      maxTokenVersion: snapV2.tokenVersion,
      expectedCommandSeq: seqV2,
      stopCondition: {
        origin: "https://core.example.com",
        coreId: "core-rot",
        sessionId: "sess-rot",
        loginGeneration: snapV2.loginGeneration,
        tokenVersion: snapV2.tokenVersion,
      },
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-rot",
        sessionId: "sess-rot",
        loginGeneration: snapV2.loginGeneration,
        tokenVersion: snapV2.tokenVersion,
      },
      reason: "stale_v2_after_record_failure",
    });
    expect(v2OfflineStop.skipped).toBe(false);
    // Watcher/gate MUST cancel the stale V2 conditional stop back to active V3 WITHOUT stopping V3!
    await waitUntil(
      () => daemon.locks.readDesiredState().desiredState === "active" && daemon.locks.readDesiredState().tokenVersion === 3,
      3_000,
      "s209 v2 conditional stop cancelled to active v3",
    );
    expect(currentNode!.stopAllCalls).toBe(0);
    expect(daemon.canAcceptNewWork()).toBe(true);
    expect(daemon.getSessionSnapshot().state).toBe("active");
    expect(daemon.getSessionSnapshot().token).toBe("tok-v3");
    const diskV3 = JSON.parse(safeStorage.decryptString(readFileSync(path.join(profileDir, "daemon", "session.bin")))) as { token?: string; tokenVersion?: number };
    expect(diskV3.token).toBe("tok-v3");
    expect(diskV3.tokenVersion).toBe(3);

    // 3. Subsequent UNCONDITIONAL stop (`stopCondition: null`) MUST still stop V3 cleanly!
    const uncondStop = await daemon.executeStopIntent("stopped_by_user", { reason: "user_unconditional_stop" });
    expect(uncondStop.verified).toBe(true);
    expect(uncondStop.skipped).toBeUndefined();
    expect(currentNode!.stopAllCalls).toBe(1);
    expect(daemon.locks.readDesiredState().desiredState).toBe("stopped_by_user");
    expect(daemon.locks.readDesiredState().stopCondition ?? null).toBeNull();

    // 4. Cold-start `runCleanupOnly` guard (S2.09): `desired-state.json` has a stale V1 `stopCondition` while
    //    `session.bin` already holds unexpired V2 -> cold start cancels the stale conditional stop back to `active`
    //    WITHOUT running cleanup or killing V2!
    const coldDir = makeTempDir("nex-s209-cold-");
    mkdirSync(path.join(coldDir, "daemon"), { recursive: true });
    writeFileSync(
      path.join(coldDir, "daemon", "session.bin"),
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        loginGeneration: 1,
        tokenVersion: 2,
        sessionId: "sess-cold",
        coreId: "core-cold",
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-cold-v2",
        expiresAt: Date.now() + 3_600_000,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const coldLocks = new ProfileLockManager(coldDir);
    await coldLocks.submitStopIntent({
      targetState: "stopped_by_user",
      stopCondition: {
        origin: "https://core.example.com",
        coreId: "core-cold",
        sessionId: "sess-cold",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-cold",
        sessionId: "sess-cold",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "cold_start_stale_v1",
    });
    let coldCleanupCalled = 0;
    let coldRequestCount = 0;
    const coldDaemon = new NexBotDesktopDaemon({
      profileDir: coldDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(coldDir, "s209-cold"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: async (_origin, route) => {
        coldRequestCount += 1;
        if (route === "/api/session") return { authenticated: true, sessionId: "sess-cold", coreId: "core-cold", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-cold" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-cold", token: "dt-cold", credentialId: "cred-cold" };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => {
            coldCleanupCalled += 1;
            return { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const };
          },
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => coldDaemon.releaseAndClose());
    const coldStart = await coldDaemon.start();
    expect(coldStart.mode).toBe("running");
    expect(coldCleanupCalled).toBe(0);
    expect(coldStart.ledger.desiredState).toBe("active");
    expect(coldStart.ledger.tokenVersion).toBe(2);
    expect(coldDaemon.getSessionSnapshot().state).toBe("active");
    expect(coldDaemon.getSessionSnapshot().token).toBe("tok-cold-v2");
    await waitUntil(() => coldRequestCount >= 1, 3_000, "s209 cold stubbed request");
    expect(coldRequestCount).toBeGreaterThanOrEqual(1);
  });

  it("verifies disk session.bin strictly during conditional clear across expired match, lower/higher tokenVersion mismatch, corrupt file, and EACCES delete retry (S2.21)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    // (a) Exact match on an EXPIRED `session.bin` (`expiresAt < now`) -> MUST delete & return `verified: true` with `clearSessionTarget` cleared!
    const expDir = makeTempDir("nex-s221-expired-");
    mkdirSync(path.join(expDir, "daemon"), { recursive: true });
    const expSessionPath = path.join(expDir, "daemon", "session.bin");
    writeFileSync(
      expSessionPath,
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        loginGeneration: 1,
        tokenVersion: 1,
        sessionId: "sess-exp",
        coreId: "core-exp",
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-exp",
        expiresAt: Date.now() - 60_000,
        refreshCeiling: 0,
        updatedAt: Date.now() - 120_000,
      })),
    );
    const expLocks = new ProfileLockManager(expDir);
    await expLocks.submitStopIntent({
      targetState: "stopped_by_user",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-exp",
        sessionId: "sess-exp",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "clear_expired_exact_match",
    });
    const expDaemon = new NexBotDesktopDaemon({
      profileDir: expDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(expDir, "s221-exp"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => expDaemon.releaseAndClose());
    const expRes = await expDaemon.start();
    expect(expRes.mode).toBe("cleanup_only");
    expect(expRes.verified).toBe(true);
    expect(existsSync(expSessionPath)).toBe(false);
    expect(expRes.ledger.clearSessionTarget).toBeUndefined();
    expect(expRes.ledger.clearedSessionReceipt).toEqual({
      commandSeq: expRes.ledger.commandSeq,
      target: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-exp",
        sessionId: "sess-exp",
        loginGeneration: 1,
        tokenVersion: 1,
      },
    });

    // (b) Same-generation LOWER tokenVersion (disk=1, target=2) AND HIGHER tokenVersion (disk=2, target=1) -> exact mismatch, file preserved!
    const lowVerDir = makeTempDir("nex-s221-lowver-");
    mkdirSync(path.join(lowVerDir, "daemon"), { recursive: true });
    const lowVerPath = path.join(lowVerDir, "daemon", "session.bin");
    writeFileSync(
      lowVerPath,
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        loginGeneration: 1,
        tokenVersion: 1,
        sessionId: "sess-lv",
        coreId: "core-lv",
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-lv-1",
        expiresAt: Date.now() + 3_600_000,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const lowVerLocks = new ProfileLockManager(lowVerDir);
    await lowVerLocks.submitStopIntent({
      targetState: "stopped_by_user",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-lv",
        sessionId: "sess-lv",
        loginGeneration: 1,
        tokenVersion: 2,
      },
      reason: "target_v2_vs_disk_v1",
    });
    const lowVerDaemon = new NexBotDesktopDaemon({
      profileDir: lowVerDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(lowVerDir, "s221-lv"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => lowVerDaemon.releaseAndClose());
    const lowVerRes = await lowVerDaemon.start();
    expect(lowVerRes.verified).toBe(true);
    expect(existsSync(lowVerPath)).toBe(true);
    expect(lowVerRes.ledger.clearSessionTarget).toBeUndefined();
    // First-time disk mismatch preserves disk V1 and MUST NOT issue a false clearedSessionReceipt for V2!
    expect(lowVerRes.ledger.clearedSessionReceipt).toBeUndefined();
    const keptLow = JSON.parse(safeStorage.decryptString(readFileSync(lowVerPath))) as { tokenVersion?: number };
    expect(keptLow.tokenVersion).toBe(1);

    // (c) Corrupt / unreadable `session.bin` -> MUST return `verified: false`, report `session_clear`, and retain `clearSessionTarget`!
    const badDir = makeTempDir("nex-s221-corrupt-");
    mkdirSync(path.join(badDir, "daemon"), { recursive: true });
    writeFileSync(path.join(badDir, "daemon", "session.bin"), Buffer.from("corrupted-ciphertext"));
    const badLocks = new ProfileLockManager(badDir);
    await badLocks.submitStopIntent({
      targetState: "stopped_by_user",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-bad",
        sessionId: "sess-bad",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "clear_corrupt_session",
    });
    const badDaemon = new NexBotDesktopDaemon({
      profileDir: badDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(badDir, "s221-bad"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => badDaemon.releaseAndClose());
    const badRes = await badDaemon.start();
    expect(badRes.mode).toBe("cleanup_only");
    expect(badRes.verified).toBe(false);
    expect(badRes.ledger.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin")).toBe(true);
    expect(badRes.ledger.clearSessionTarget?.sessionId).toBe("sess-bad");

    // (d) Delete throws `EACCES` -> `verified: false` + retains `clearSessionTarget` -> retry after recovery deletes & verifies!
    const eaccesDir = makeTempDir("nex-s221-eacces-");
    mkdirSync(path.join(eaccesDir, "daemon"), { recursive: true });
    const eaccesPath = path.join(eaccesDir, "daemon", "session.bin");
    writeFileSync(
      eaccesPath,
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        loginGeneration: 1,
        tokenVersion: 1,
        sessionId: "sess-eacces",
        coreId: "core-eacces",
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-eacces",
        expiresAt: Date.now() + 3_600_000,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const eaccesLocks = new ProfileLockManager(eaccesDir);
    await eaccesLocks.submitStopIntent({
      targetState: "stopped_by_user",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-eacces",
        sessionId: "sess-eacces",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "clear_eacces_retry",
    });
    const dFail = new NexBotDesktopDaemon({
      profileDir: eaccesDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(eaccesDir, "s221-ea1"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      unlinkFile: (p) => {
        if (path.basename(p) === "session.bin") {
          throw Object.assign(new Error("EACCES: permission denied"), { code: "EACCES" });
        }
        unlinkSync(p);
      },
    });
    cleanups.push(() => dFail.releaseAndClose());
    const eaFail = await dFail.start();
    expect(eaFail.mode).toBe("cleanup_only");
    expect(eaFail.verified).toBe(false);
    expect(existsSync(eaccesPath)).toBe(true);
    expect(eaFail.ledger.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin")).toBe(true);
    expect(eaFail.ledger.clearSessionTarget?.sessionId).toBe("sess-eacces");

    // Second pass after `EACCES` clears -> deletes `session.bin`, removes `clearSessionTarget`, advances `cleanupCompletedSeq`!
    const dRetry = new NexBotDesktopDaemon({
      profileDir: eaccesDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(eaccesDir, "s221-ea2"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => dRetry.releaseAndClose());
    const eaOk = await dRetry.start();
    expect(eaOk.mode).toBe("cleanup_only");
    expect(eaOk.verified).toBe(true);
    expect(existsSync(eaccesPath)).toBe(false);
    expect(eaOk.ledger.unverifiedTargets).toEqual([]);
    expect(eaOk.ledger.clearSessionTarget).toBeUndefined();
    expect(eaOk.ledger.cleanupCompletedSeq).toBe(eaOk.ledger.commandSeq);
  });

  it("verifies persisted CLI launches on revocation when bridge exists before bound (S2.06) and catches active-crash persisted node_calls on first stop (S2.07)", async () => {
    // 1. S2.06: CLI bridge exists BEFORE `bound` (still on `"local"` scope) -> revocation STILL runs persisted check!
    const preBoundDir = makeTempDir("nex-s206-prebound-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let persistedCliChecked = 0;
    const preEndpoint = makeTestIpcEndpoint(preBoundDir, "s206-pb");
    const preDaemon = new NexBotDesktopDaemon({
      profileDir: preBoundDir,
      safeStorage,
      ipcEndpoint: preEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-pb" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-pb", token: "dt-pb", credentialId: "cred-pb" };
        if (route.startsWith("/api/devices/binding")) return { deviceId: "dev-pb", status: "revoked", credentialId: null };
        return { ok: true };
      },
      createNode: (dir) => {
        mkdirSync(path.join(dir, "node"), { recursive: true });
        const testNode = makeTestDeviceNode();
        // Bridge exists, but `hasBoundBridgeForScope` returns false (simulating pre-`bound` `"local"` scope)!
        (testNode.node as { bridge?: unknown; hasBoundBridgeForScope?: (s: string | null) => boolean }).bridge = {
          getScopeKey: () => "local",
          openOwnedProvenance: () => [],
          activeSessionCount: () => 0,
          pendingApprovalCount: () => 0,
        };
        (testNode.node as { hasBoundBridgeForScope?: (s: string | null) => boolean }).hasBoundBridgeForScope = () => false;
        return testNode;
      },
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => {
            persistedCliChecked += 1;
            return { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [{ launchId: "prebound-launch", address: "term-pb", detail: "alive" }], hcListStatus: "verified" as const, runtimesStatus: "verified" as const };
          },
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => preDaemon.releaseAndClose());
    await preDaemon.start();
    const preCli = new DaemonIpcClient({ endpoint: preEndpoint, platform: "linux" });
    cleanups.push(() => preCli.close());
    await preCli.connect();
    await preCli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await preCli.call("get_state")) as { deviceId?: string }).deviceId === "dev-pb", 3_000, "s206-pb bind");
    expect(await preDaemon.checkDeviceBinding()).toMatchObject({ status: "device_revoked" });
    expect(persistedCliChecked).toBeGreaterThanOrEqual(1);
    expect(preDaemon.locks.readDesiredState().cleanupOutcome).toBe("partial_unknown");

    // 2. S2.07: active-crash persisted `unknown` `device.exec` in `node.db` MUST be caught even on the FIRST normal stop after bound!
    const crashDir = makeTempDir("nex-s207-active-crash-");
    const { createHash } = await import("node:crypto");
    const wsHash = createHash("sha256").update(JSON.stringify(["https://core.example.com", "c1", "workspace", "ws-cr"])).digest("hex");
    const crashNodeDir = path.join(crashDir, "devices", wsHash, "node");
    mkdirSync(crashNodeDir, { recursive: true });
    const db = new DatabaseSync(path.join(crashNodeDir, "node.db"));
    db.exec(`
      CREATE TABLE node_calls (
        binding_id TEXT NOT NULL,
        call_id TEXT NOT NULL,
        capability TEXT NOT NULL,
        status TEXT NOT NULL,
        process_identity_json TEXT,
        version INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (binding_id, call_id)
      );
    `);
    db.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "ws-cr:dev-cr",
      "prior-crash-exec-noid",
      "device.exec",
      "unknown",
      null,
    );
    db.close();

    const crashEndpoint = makeTestIpcEndpoint(crashDir, "s207-cr");
    const crashDaemon = new NexBotDesktopDaemon({
      profileDir: crashDir,
      safeStorage,
      ipcEndpoint: crashEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-cr" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-cr", token: "dt-cr", credentialId: "cred-cr" };
        return { ok: true };
      },
      createNode: () => {
        const testNode = makeTestDeviceNode();
        (testNode.node as { hasBoundBridgeForScope?: (s: string | null) => boolean }).hasBoundBridgeForScope = () => true;
        return testNode;
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => crashDaemon.releaseAndClose());
    await crashDaemon.start();
    const crashCli = new DaemonIpcClient({ endpoint: crashEndpoint, platform: "linux" });
    cleanups.push(() => crashCli.close());
    await crashCli.connect();
    await crashCli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await crashCli.call("get_state")) as { deviceId?: string }).deviceId === "dev-cr", 3_000, "s207-cr bind");

    const firstStop = await crashDaemon.executeStopIntent("stopped_by_user", { reason: "first_stop_after_active_crash" });
    expect(firstStop.verified).toBe(false);
    expect(firstStop.unverifiedTargets.some((u) => u.id === "prior-crash-exec-noid")).toBe(true);
  });

  it("freezes IPC and rejects late stop execution when releaseAndClose() is waiting on slow DB close (S2.08)", async () => {
    const profileDir = makeTempDir("nex-s208-interleave-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    let closeStarted!: () => void;
    const closeStartedPromise = new Promise<void>((r) => { closeStarted = r; });
    let releaseClose!: () => void;
    const closeGate = new Promise<void>((r) => { releaseClose = r; });

    const endpoint = makeTestIpcEndpoint(profileDir, "s208-int");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-208", token: "dt-208", credentialId: "cred-208" };
        return { ok: true };
      },
      createNode: () =>
        makeTestDeviceNode({
          closeImpl: async () => {
            closeStarted();
            await closeGate;
          },
        }),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === "dev-208", 3_000, "s208-int bind");

    let releaseDone = false;
    const closingPromise = daemon.releaseAndClose().then(() => { releaseDone = true; });
    await closeStartedPromise;

    // While `releaseAndClose` is blocked on DB close:
    // 1. Late `executeStopIntent` MUST be rejected rather than running after close!
    await expect(daemon.executeStopIntent("stopped_by_user", { reason: "late_during_close" })).rejects.toThrow(/closing/i);
    // 2. Second writer MUST STILL be rejected because runtime.lock is held until DB closes!
    expect(releaseDone).toBe(false);
    await expect(new ProfileLockManager(profileDir).acquireRuntimeLock()).rejects.toThrow(/already held/i);

    releaseClose();
    await closingPromise;
    expect(releaseDone).toBe(true);
  });

  it("resolves persisted device_computer unverified target across probe error -> verified exit -> restart (S2.07)", async () => {
    const profileDir = makeTempDir("nex-s207-comp-3step-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const { createHash } = await import("node:crypto");
    const wsHash = createHash("sha256").update(JSON.stringify(["https://core.example.com", "c1", "workspace", "ws-comp"])).digest("hex");
    const wsFolder = path.join(profileDir, "devices", wsHash);
    const nodeDir = path.join(wsFolder, "node");
    mkdirSync(nodeDir, { recursive: true });
    const nonSelfPid = process.pid + 60_000;
    const scopeKey = deriveScopeKey(
      { osUser: currentOsUser(), profileDir: nodeDir, origin: "https://core.example.com", workspaceCoreId: "ws-comp", deviceId: "dev-comp" },
      "linux",
    ).scopeKey;
    writeFileSync(
      path.join(wsFolder, "binding.bin"),
      safeStorage.encryptString(JSON.stringify({
        deviceId: "dev-comp",
        token: "dt-comp",
        origin: "https://core.example.com",
        sessionId: "s1",
        workspaceCoreId: "ws-comp",
        scopeKey,
        credentialId: "cred-comp",
      })),
    );
    const db = new DatabaseSync(path.join(nodeDir, "node.db"));
    db.exec(`
      CREATE TABLE node_calls (
        binding_id TEXT NOT NULL,
        call_id TEXT NOT NULL,
        capability TEXT NOT NULL,
        status TEXT NOT NULL,
        process_identity_json TEXT,
        version INTEGER NOT NULL DEFAULT 1,
        PRIMARY KEY (binding_id, call_id)
      );
    `);
    db.prepare("INSERT INTO node_calls (binding_id, call_id, capability, status, process_identity_json) VALUES (?, ?, ?, ?, ?)").run(
      "ws-comp:dev-comp",
      "call-comp-3step",
      "device.computer",
      "running",
      JSON.stringify({ kind: "device_computer", pid: nonSelfPid, processCreateTime: "Tue Dec 19 12:00:00 2026" }),
    );
    db.close();

    const locks = new ProfileLockManager(profileDir);
    const stop = await locks.submitStopIntent({ targetState: "stopped_by_user", scopeKey, reason: "comp_3step" });

    // Step 1: non-self PID probe error -> `device_computer` lands in `unverifiedTargets`, seq does NOT advance!
    const d1 = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s207-c1"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({ setScope: () => {}, stopAllOwned: async () => ({ stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }), detach: async () => {}, waitForClosed: async () => true }) as unknown as CliAgentBridge,
      verifyPersistedNodeCallsOptions: { probePid: () => "unknown" },
    });
    cleanups.push(() => d1.releaseAndClose());
    const r1 = await d1.start();
    expect(r1.mode).toBe("cleanup_only");
    expect(r1.verified).toBe(false);
    expect(r1.ledger.unverifiedTargets.some((u) => u.kind === "device_computer" && u.id === "call-comp-3step")).toBe(true);
    expect(r1.ledger.cleanupCompletedSeq).toBeLessThan(stop.ledger.commandSeq);

    // Step 2: PID definitively absent -> `node.db` records `verifiedExited: true`, `device_computer` settles & seq advances!
    const d2 = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s207-c2"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({ setScope: () => {}, stopAllOwned: async () => ({ stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }), detach: async () => {}, waitForClosed: async () => true }) as unknown as CliAgentBridge,
      verifyPersistedNodeCallsOptions: { probePid: () => "absent" },
    });
    cleanups.push(() => d2.releaseAndClose());
    const r2 = await d2.start();
    expect(r2.mode).toBe("cleanup_only");
    expect(r2.verified).toBe(true);
    expect(r2.ledger.cleanupOutcome).toBe("verified");
    expect(r2.ledger.cleanupCompletedSeq).toBe(stop.ledger.commandSeq);
    expect(r2.ledger.unverifiedTargets).toEqual([]);

    // Step 3: Restarted Daemon (`autoRelaunch: true`) stays verified stopped without re-entering cleanup_only!
    const d3 = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      autoRelaunch: true,
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s207-c3"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => d3.releaseAndClose());
    const r3 = await d3.start();
    expect(r3.mode).toBe("stopped");
    expect(r3.verified).toBe(true);
    expect(r3.ledger.cleanupOutcome).toBe("verified");
    expect(r3.ledger.cleanupCompletedSeq).toBe(stop.ledger.commandSeq);
  });

  it("blocks cross-origin and same-origin mismatched setSession replies BEFORE mutating controller or firing onSessionChanged -> applier callback chain (S2.34)", async () => {
    const profileDir = makeTempDir("nex-s234-cross-origin-");
    const daemonModule = await import("./desktop-daemon.ts");
    const cookieWrites: Array<{ origin: string; token: string }> = [];
    const broadcasts: Array<{ loginGeneration: number; tokenVersion: number; state?: unknown }> = [];
    const applyQueue: Array<Promise<unknown>> = [];
    let savedState: { origin: string; coreId: string; sessionId: string; token: string } = {
      origin: "https://core-b.example.com",
      coreId: "core-B",
      sessionId: "sess-B",
      token: "tok-B-live",
    };
    const applier = createAuthoritativeSessionApplier({
      initialVersion: { loginGeneration: 1, tokenVersion: 1 },
      setSessionCookie: (cookieOrigin, token) => {
        cookieWrites.push({ origin: cookieOrigin, token });
      },
      onCommit: (snap, committedOrigin) => {
        savedState = {
          origin: committedOrigin,
          coreId: String(snap.coreId ?? ""),
          sessionId: String(snap.sessionId ?? ""),
          token: String(snap.token ?? ""),
        };
      },
      onBroadcast: (evt) => {
        broadcasts.push(evt);
      },
    });
    const drainApplier = async () => {
      await Promise.allSettled(applyQueue.splice(0));
    };

    // Wire `ClientDaemonController.onSessionChanged` DIRECTLY into `applier.apply(..., { broadcast: true })`
    // (mirroring Electron main's real callback chain in `electron/nex-client-main.mjs`, S2.34)!
    const ctrl = new ClientDaemonController({
      daemonModule,
      profileDir,
      runtime: { runtimeDir: profileDir, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      onSessionChanged: (snap: Record<string, unknown>) => {
        applyQueue.push(applier.apply(snap, { broadcast: true }));
      },
    });
    ctrl.applySessionSnapshot({
      state: "active",
      origin: "https://core-b.example.com",
      coreId: "core-B",
      sessionId: "sess-B",
      token: "tok-B-live",
      loginGeneration: 2,
      tokenVersion: 1,
    });
    await drainApplier();
    cookieWrites.length = 0;
    broadcasts.length = 0;
    const snapBeforeRejections = { ...ctrl.sessionSnapshot() };

    // 1. Late `setSession` for Account A (gen=1, origin A) returns stale gen=1 snapshot matching A -> rejected monotonically!
    (ctrl as unknown as { client: { isConnected: boolean; call: () => Promise<Record<string, unknown>> } }).client = {
      isConnected: true,
      call: async () => ({
        accepted: true,
        session: {
          state: "active",
          origin: "https://core-a.example.com",
          coreId: "core-A",
          sessionId: "sess-A",
          token: "tok-A-late",
          loginGeneration: 1,
          tokenVersion: 1,
        },
      }),
    };
    const lateA = await ctrl.setSession(
      { origin: "https://core-a.example.com", coreId: "core-A", sessionId: "sess-A", token: "tok-A-late", expiresAt: Date.now() + 3_600_000 },
      { interactive: true, isNewLogin: true, expectedCommandSeq: 1 },
    );
    await drainApplier();
    expect(lateA.accepted).toBe(false);
    expect(lateA.reason).toBe("superseded_by_newer_session");
    expect(cookieWrites).toEqual([]);
    expect(broadcasts).toEqual([]);
    expect(ctrl.sessionSnapshot()).toEqual(snapBeforeRejections);

    // 2. Direct applier cross-origin check with A's `expectedIdentity` MUST reject with `identity_mismatch`!
    expect(lateA.session).toEqual(snapBeforeRejections);
    const crossOriginAttempt = await applier.apply(snapBeforeRejections, {
      expectedIdentity: { origin: "https://core-a.example.com", coreId: "core-A", sessionId: "sess-A" },
    });
    expect(crossOriginAttempt.applied).toBe(false);
    expect(crossOriginAttempt.reason).toBe("identity_mismatch");
    expect(cookieWrites).toEqual([]);
    expect(broadcasts).toEqual([]);
    expect(savedState).toEqual({
      origin: "https://core-b.example.com",
      coreId: "core-B",
      sessionId: "sess-B",
      token: "tok-B-live",
    });

    // 3. Cross-origin mismatch with NEWER version (gen=2, ver=2 for B) returned to login request A:
    //    MUST NOT call `applySessionSnapshot` / `onSessionChanged` -> `savedState`, `cookieWrites`, `broadcasts`,
    //    and `ctrl.sessionSnapshot()` ALL stay completely untouched!
    (ctrl as unknown as { client: { isConnected: boolean; call: () => Promise<Record<string, unknown>> } }).client = {
      isConnected: true,
      call: async () => ({
        accepted: true,
        session: {
          state: "active",
          origin: "https://core-b.example.com",
          coreId: "core-B",
          sessionId: "sess-B",
          token: "tok-B-v2",
          loginGeneration: 2,
          tokenVersion: 2,
        },
      }),
    };
    const mismatchedCrossOrigin = await ctrl.setSession(
      { origin: "https://core-a.example.com", coreId: "core-A", sessionId: "sess-A", token: "tok-A-new", expiresAt: Date.now() + 3_600_000 },
      { interactive: true, isNewLogin: true, expectedCommandSeq: 1 },
    );
    await drainApplier();
    expect(mismatchedCrossOrigin.accepted).toBe(false);
    expect(mismatchedCrossOrigin.reason).toBe("session_identity_mismatch");
    expect(cookieWrites).toEqual([]);
    expect(broadcasts).toEqual([]);
    expect(savedState).toEqual({
      origin: "https://core-b.example.com",
      coreId: "core-B",
      sessionId: "sess-B",
      token: "tok-B-live",
    });
    expect(ctrl.sessionSnapshot()).toEqual(snapBeforeRejections);

    // 4. Same-origin different-session mismatch (gen=3, ver=1 for `sess-B-other` on same origin B) returned to request for `sess-B-req`:
    //    MUST also NOT call `applySessionSnapshot` / `onSessionChanged`!
    (ctrl as unknown as { client: { isConnected: boolean; call: () => Promise<Record<string, unknown>> } }).client = {
      isConnected: true,
      call: async () => ({
        accepted: true,
        session: {
          state: "active",
          origin: "https://core-b.example.com",
          coreId: "core-B",
          sessionId: "sess-B-other",
          token: "tok-B-other",
          loginGeneration: 3,
          tokenVersion: 1,
        },
      }),
    };
    const mismatchedSameOrigin = await ctrl.setSession(
      { origin: "https://core-b.example.com", coreId: "core-B", sessionId: "sess-B-req", token: "tok-B-req", expiresAt: Date.now() + 3_600_000 },
      { interactive: true, isNewLogin: true, expectedCommandSeq: 1 },
    );
    await drainApplier();
    expect(mismatchedSameOrigin.accepted).toBe(false);
    expect(mismatchedSameOrigin.reason).toBe("session_identity_mismatch");
    expect(cookieWrites).toEqual([]);
    expect(broadcasts).toEqual([]);
    expect(savedState).toEqual({
      origin: "https://core-b.example.com",
      coreId: "core-B",
      sessionId: "sess-B",
      token: "tok-B-live",
    });
    expect(ctrl.sessionSnapshot()).toEqual(snapBeforeRejections);

    // 5. Rejected `setSession` (`accepted: false` carrying newer session payload) MUST NOT mutate controller or applier!
    (ctrl as unknown as { client: { isConnected: boolean; call: () => Promise<Record<string, unknown>> } }).client = {
      isConnected: true,
      call: async () => ({
        accepted: false,
        reason: "stop_preempted",
        session: {
          state: "active",
          origin: "https://core-b.example.com",
          coreId: "core-B",
          sessionId: "sess-B",
          token: "tok-B-v99",
          loginGeneration: 9,
          tokenVersion: 9,
        },
      }),
    };
    const rejectedReply = await ctrl.setSession(
      { origin: "https://core-b.example.com", coreId: "core-B", sessionId: "sess-B", token: "tok-B-req", expiresAt: Date.now() + 3_600_000 },
      { interactive: true, isNewLogin: false, expectedCommandSeq: 1 },
    );
    await drainApplier();
    expect(rejectedReply.accepted).toBe(false);
    expect(rejectedReply.reason).toBe("stop_preempted");
    expect(cookieWrites).toEqual([]);
    expect(broadcasts).toEqual([]);
    expect(savedState.token).toBe("tok-B-live");
    expect(ctrl.sessionSnapshot()).toEqual(snapBeforeRejections);
  });

  it("handles failing IPC requests without unhandledRejection, keeps ping alive, and drains on releaseAndClose (R4.01)", async () => {
    const profileDir = makeTempDir("nex-r401-ipc-reject-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const endpoint = makeTestIpcEndpoint(profileDir, "r401");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();

    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();

    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => { unhandled.push(reason); };
    process.on("unhandledRejection", onUnhandled);
    try {
      await expect(cli.call("reconcile", { callId: "c1", version: 1 })).rejects.toThrow(/未连接/);
      await expect(cli.call("set_session", { session: null })).rejects.toThrow(/Invalid session payload/i);
      await new Promise((r) => setTimeout(r, 30));
      expect(unhandled).toEqual([]);

      const pingRes = (await cli.call("ping")) as { ok?: boolean; pid?: number; tier?: string };
      expect(pingRes.ok).toBe(true);
      expect(pingRes.pid).toBe(process.pid);
      expect(pingRes.tier).toBe("gui_trusted");
    } finally {
      process.off("unhandledRejection", onUnhandled);
    }

    await daemon.releaseAndClose();
    expect((daemon as unknown as { inFlightIpcHandlers: Set<unknown> }).inFlightIpcHandlers.size).toBe(0);
  });

  it("aborts late refreshSessionIfNeeded once conditional stop enters in_progress cleanup, keeping runtime, receipt, and ledger consistent (S2.09)", async () => {
    const profileDir = makeTempDir("nex-s209-late-refresh-after-inprog-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const ep = makeTestIpcEndpoint(profileDir, "s209-late-ref");

    let refreshRequestEntered!: () => void;
    const refreshRequestEnteredPromise = new Promise<void>((r) => { refreshRequestEntered = r; });
    let releaseRefreshResponse!: () => void;
    const refreshResponseGate = new Promise<void>((r) => { releaseRefreshResponse = r; });

    let nodeShutdownEntered!: () => void;
    const nodeShutdownEnteredPromise = new Promise<void>((r) => { nodeShutdownEntered = r; });
    let releaseNodeShutdown!: () => void;
    const nodeShutdownGate = new Promise<void>((r) => { releaseNodeShutdown = r; });

    let activeNode: ReturnType<typeof makeTestDeviceNode> | null = null;
    const broadcasts: Array<{ state?: string; loginGeneration?: number; tokenVersion?: number }> = [];

    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: ep,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "sess-lr", coreId: "core-lr", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-lr" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-lr", token: "dt-lr", credentialId: "cred-lr" };
        if (route === "/api/auth/refresh") {
          refreshRequestEntered();
          await refreshResponseGate;
          return {
            token: "tok-v2-late",
            sessionId: "sess-lr",
            coreId: "core-lr",
            expiresAt: Date.now() + 7_200_000,
          };
        }
        return { ok: true };
      },
      createNode: () => {
        const tn = makeTestDeviceNode({
          shutdownBehavior: async () => {
            nodeShutdownEntered();
            await nodeShutdownGate;
            return {
              verified: true,
              activeCallsAborted: 0,
              approvalsClosedGone: 0,
              cliCleanup: { stopped: [], failed: [], unverified: [], hcListStatus: "verified", runtimesStatus: "verified" },
              unverifiedCommands: [],
            };
          },
        });
        activeNode = tn;
        return tn;
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => {
      releaseRefreshResponse();
      releaseNodeShutdown();
      return daemon.releaseAndClose();
    });
    await daemon.start();

    const cli = new DaemonIpcClient({
      endpoint: ep,
      platform: "linux",
      inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }),
      onEvent: (event, payload) => {
        if (event === "sessionChanged" && payload && typeof payload === "object") {
          broadcasts.push(payload as { state?: string; loginGeneration?: number; tokenVersion?: number });
        }
      },
    });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("subscribe", {});
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-v1", coreId: "core-lr", sessionId: "sess-lr", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemon.publicState().deviceId === "dev-lr", 3_000, "s209-late-ref bind");
    broadcasts.length = 0;
    const snapV1 = daemon.getSessionSnapshot();
    const seqV1 = daemon.locks.readDesiredState().commandSeq;

    // 1. Start real `refreshSessionIfNeeded(true)` and pause BEFORE `/api/auth/refresh` returns!
    const refreshTask = daemon.refreshSessionIfNeeded(true);
    await refreshRequestEnteredPromise;

    // 2. Submit matching V1 conditional stop and wait until cleanup hits `in_progress` + node shutdown gate!
    const stopPromise = daemon.executeStopIntent("stopped_by_user", {
      reason: "conditional_v1_stop",
      expectedIdentity: {
        origin: "https://core.example.com",
        coreId: "core-lr",
        sessionId: "sess-lr",
        loginGeneration: snapV1.loginGeneration,
        tokenVersion: snapV1.tokenVersion,
        expectedCommandSeq: seqV1,
      },
    });
    await nodeShutdownEnteredPromise;
    expect(daemon.locks.readDesiredState().cleanupOutcome).toBe("in_progress");
    expect(daemon.canAcceptNewWork()).toBe(false);

    // 3. Release late V2 refresh response while cleanup is mid-flight -> refresh MUST abort completely!
    releaseRefreshResponse();
    await refreshTask;
    expect(daemon.locks.readDesiredState().desiredState).toBe("stopping");
    expect(daemon.locks.readDesiredState().cleanupOutcome).toBe("in_progress");
    expect(daemon.getSessionSnapshot().tokenVersion).toBe(1);
    const diskMidStop = JSON.parse(safeStorage.decryptString(readFileSync(path.join(profileDir, "daemon", "session.bin")))) as { token?: string; tokenVersion?: number };
    expect(diskMidStop.token).toBe("tok-v1");
    expect(diskMidStop.tokenVersion).toBe(1);
    expect(broadcasts.some((b) => b.tokenVersion === 2)).toBe(false);

    // 4. Release node shutdown gate -> runtime, receipt, and ledger are ALL 100% consistent (`stopped_by_user` + `verified`)!
    releaseNodeShutdown();
    const stopRes = await stopPromise;
    expect(stopRes.skipped).toBeUndefined();
    expect(stopRes.verified).toBe(true);
    expect(stopRes.stage).toBe("cleanup_verified");
    expect(activeNode!.shutdownCalls.length).toBe(1);
    const finalLedger = daemon.locks.readDesiredState();
    expect(finalLedger.desiredState).toBe("stopped_by_user");
    expect(finalLedger.cleanupOutcome).toBe("verified");
    expect(finalLedger.cleanupCompletedSeq).toBe(finalLedger.commandSeq);
    expect(finalLedger.tokenVersion).toBe(1);
  });

  it("never lets a later stale conditional stop cancel a prior unconditional stop, wipe unverified targets, or auto-resume stopped_by_user (R6.01)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const writeV2Session = (dir: string) => {
      mkdirSync(path.join(dir, "daemon"), { recursive: true });
      writeFileSync(
        path.join(dir, "daemon", "session.bin"),
        safeStorage.encryptString(JSON.stringify({
          version: 1,
          loginGeneration: 1,
          tokenVersion: 2,
          sessionId: "sess-r601",
          coreId: "core-r601",
          origin: "https://core.example.com",
          name: "PC",
          token: "tok-v2",
          expiresAt: Date.now() + 3_600_000,
          refreshCeiling: 0,
          updatedAt: Date.now(),
        })),
      );
    };
    const stubRequest: CoreRequestFn = async (_origin, route) => {
      if (route === "/api/session") return { authenticated: true, sessionId: "sess-r601", coreId: "core-r601", expiresAt: Date.now() + 3_600_000 };
      if (route === "/api/state") return { sync: { coreId: "ws-r601" }, devices: [] };
      if (route === "/api/devices") return { deviceId: "dev-r601", token: "dt-r601", credentialId: "cred-r601" };
      return { ok: true };
    };

    // Case 1: Prior UNCONDITIONAL stop (empty pendingCleanup) -> later stale V1 conditional stop while disk has V2 ->
    //         ledger stays unconditional (`stopCondition == null`) and cold start executes real cleanup!
    const dir1 = makeTempDir("nex-r601-uncond-empty-");
    writeV2Session(dir1);
    const wsHash1 = (await import("node:crypto")).createHash("sha256").update(JSON.stringify(["https://core.example.com", "core-r601", "workspace", "ws-r601"])).digest("hex");
    const wsDir1 = path.join(dir1, "devices", wsHash1);
    const nodeDir1 = path.join(wsDir1, "node");
    mkdirSync(nodeDir1, { recursive: true });
    const scopeKey1 = deriveScopeKey(
      { osUser: currentOsUser(), profileDir: nodeDir1, origin: "https://core.example.com", workspaceCoreId: "ws-r601", deviceId: "dev-r601" },
      "linux",
    ).scopeKey;
    writeFileSync(
      path.join(wsDir1, "binding.bin"),
      safeStorage.encryptString(JSON.stringify({
        deviceId: "dev-r601",
        token: "dt-r601",
        origin: "https://core.example.com",
        sessionId: "sess-r601",
        workspaceCoreId: "ws-r601",
        scopeKey: scopeKey1,
        credentialId: "cred-r601",
      })),
    );
    const locks1 = new ProfileLockManager(dir1);
    await locks1.submitResumeActive({ loginGeneration: 1, tokenVersion: 1, scopeKey: scopeKey1, interactiveUserAction: true });
    const uncond1 = await locks1.submitStopIntent({ targetState: "stopped_by_user", scopeKey: scopeKey1, stopCondition: null, reason: "prior_uncond" });
    expect(uncond1.ledger.stopCondition ?? null).toBeNull();
    const staleCond1 = await locks1.submitStopIntent({
      targetState: "stopped_by_user",
      maxLoginGeneration: 1,
      maxTokenVersion: 1,
      stopCondition: { origin: "https://core.example.com", coreId: "core-r601", sessionId: "sess-r601", loginGeneration: 1, tokenVersion: 1 },
      reason: "later_stale_cond",
    });
    expect(staleCond1.skipped).toBe(false);
    expect(staleCond1.ledger.stopCondition ?? null).toBeNull();
    let cleanupCalled1 = 0;
    const d1 = new NexBotDesktopDaemon({
      profileDir: dir1,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(dir1, "r601-1"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: stubRequest,
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => {
            cleanupCalled1 += 1;
            return { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const };
          },
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
    });
    cleanups.push(() => d1.releaseAndClose());
    const start1 = await d1.start();
    expect(start1.mode).toBe("cleanup_only");
    expect(start1.verified).toBe(true);
    expect(cleanupCalled1).toBe(1);
    expect(start1.ledger.desiredState).toBe("stopped_by_user");
    expect(start1.ledger.cleanupCompletedSeq).toBe(start1.ledger.commandSeq);

    // Case 2: Prior UNCONDITIONAL stop with persisted `unverifiedTargets` -> later stale V1 conditional stop ->
    //         cold start retains `unverifiedTargets` and does NOT advance `cleanupCompletedSeq`!
    const dir2 = makeTempDir("nex-r601-uncond-unverified-");
    writeV2Session(dir2);
    const locks2 = new ProfileLockManager(dir2);
    await locks2.submitResumeActive({ loginGeneration: 1, tokenVersion: 1, scopeKey: "scope-missing-r601", interactiveUserAction: true });
    const uncond2 = await locks2.submitStopIntent({ targetState: "stopped_by_user", scopeKey: "scope-missing-r601", stopCondition: null, reason: "prior_uncond_2" });
    const rtLock2 = await locks2.acquireRuntimeLock();
    await locks2.recordCleanupProgress(rtLock2, uncond2.ledger.commandSeq, {
      phase: "partial_unknown",
      unverifiedTargets: [{ kind: "herdr_scope", id: "scope-hc", reason: "prior hc failure" }],
      reason: "prior_partial",
    });
    rtLock2.release();
    const staleCond2 = await locks2.submitStopIntent({
      targetState: "stopped_by_user",
      maxLoginGeneration: 1,
      maxTokenVersion: 1,
      stopCondition: { origin: "https://core.example.com", coreId: "core-r601", sessionId: "sess-r601", loginGeneration: 1, tokenVersion: 1 },
      reason: "later_stale_cond_2",
    });
    expect(staleCond2.ledger.stopCondition ?? null).toBeNull();
    expect(staleCond2.ledger.unverifiedTargets.some((u) => u.kind === "herdr_scope" && u.id === "scope-hc")).toBe(true);
    const d2 = new NexBotDesktopDaemon({
      profileDir: dir2,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(dir2, "r601-2"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: stubRequest,
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => d2.releaseAndClose());
    const start2 = await d2.start();
    expect(start2.mode).toBe("cleanup_only");
    expect(start2.verified).toBe(false);
    expect(start2.ledger.unverifiedTargets.some((u) => u.kind === "herdr_scope" && u.id === "scope-hc")).toBe(true);
    expect(start2.ledger.cleanupCompletedSeq).toBeLessThan(start2.ledger.commandSeq);

    // Case 3: Profile ALREADY cleanly stopped (`stopped_by_user`) -> later stale V1 conditional stop while disk has V2 ->
    //         cold start cancels stale conditional stop back to `stopped_by_user` (NEVER auto-flips to `active`!)!
    const dir3 = makeTempDir("nex-r601-already-stopped-");
    writeV2Session(dir3);
    const locks3 = new ProfileLockManager(dir3);
    await locks3.submitResumeActive({ loginGeneration: 1, tokenVersion: 1, interactiveUserAction: true });
    const stop3 = await locks3.submitStopIntent({ targetState: "stopped_by_user", stopCondition: null, reason: "user_stopped" });
    const rtLock3 = await locks3.acquireRuntimeLock();
    await locks3.recordCleanupProgress(rtLock3, stop3.ledger.commandSeq, { phase: "verified", unverifiedTargets: [], reason: "clean_stop" });
    rtLock3.release();
    expect(locks3.readDesiredState().desiredState).toBe("stopped_by_user");
    const staleCond3 = await locks3.submitStopIntent({
      targetState: "stopped_by_user",
      maxLoginGeneration: 1,
      maxTokenVersion: 1,
      stopCondition: { origin: "https://core.example.com", coreId: "core-r601", sessionId: "sess-r601", loginGeneration: 1, tokenVersion: 1 },
      reason: "stale_cond_after_stopped",
    });
    expect(staleCond3.ledger.cancelRestore?.desiredState).toBe("stopped_by_user");

    const d3Auto = new NexBotDesktopDaemon({
      profileDir: dir3,
      safeStorage,
      platform: "linux",
      autoRelaunch: true,
      ipcEndpoint: makeTestIpcEndpoint(dir3, "r601-3a"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: stubRequest,
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => d3Auto.releaseAndClose());
    const start3Auto = await d3Auto.start();
    expect(start3Auto.mode).toBe("stopped");
    expect(start3Auto.ledger.desiredState).toBe("stopped_by_user");
    expect(isStopDesired(start3Auto.ledger)).toBe(true);
    expect(needsCleanupOnly(start3Auto.ledger)).toBe(false);
    expect(start3Auto.ledger.tokenVersion).toBe(2);
    expect(d3Auto.locks.readDesiredState().desiredState).toBe("stopped_by_user");
  });

  it("completes normal Windows logout chain back to login page while rejecting late V1 active snapshots (R6.02)", async () => {
    const profileDir = makeTempDir("nex-r602-normal-logout-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const daemonModule = await import("./desktop-daemon.ts");
    const ep = makeTestIpcEndpoint(profileDir, "r602-norm");
    let coreLogoutCalls = 0;

    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: ep,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "sess-r602", coreId: "core-r602", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-r602" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-r602", token: "dt-r602", credentialId: "cred-r602" };
        if (route === "/api/devices/revoke") return { revoked: true };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();

    let saved: { origin: string; coreId: string; sessionId: string; token: string } | undefined;
    let loginEpoch = 1;
    let storageCleared = 0;
    let navigatedToLogin = 0;
    const cookieWrites: Array<{ origin: string; token: string }> = [];
    const applier = createAuthoritativeSessionApplier({
      setSessionCookie: (o, t) => { cookieWrites.push({ origin: o, token: t }); },
      onCommit: (snap, nextOrigin) => {
        saved = { origin: nextOrigin, coreId: String(snap.coreId ?? ""), sessionId: String(snap.sessionId ?? ""), token: String(snap.token ?? "") };
      },
    });
    let lastAuthoritativeSession = { loginGeneration: 0, tokenVersion: 0 };
    const applyAuth = async (snap: Record<string, unknown>, opts?: { broadcast?: boolean }) => {
      const r = await applier.apply(snap, opts);
      lastAuthoritativeSession = applier.getLastVersion();
      return r;
    };

    const ctrl = new ClientDaemonController({
      daemonModule,
      profileDir,
      runtime: { runtimeDir: profileDir, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint: ep,
      inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }),
      onSessionChanged: (snap: Record<string, unknown>) => { void applyAuth(snap, { broadcast: true }); },
    });
    cleanups.push(() => ctrl.detach());
    expect(await ctrl.ensureConnected({ spawnIfNeeded: false })).not.toBeNull();
    const setRes = await ctrl.setSession(
      { origin: "https://core.example.com", name: "PC", token: "tok-v1", coreId: "core-r602", sessionId: "sess-r602", expiresAt: Date.now() + 3_600_000 },
      { interactive: true, isNewLogin: true },
    );
    await applyAuth(setRes.session as Record<string, unknown>);
    await waitUntil(() => daemon.publicState().deviceId === "dev-r602", 3_000, "r602 bind");
    expect(ctrl.sessionSnapshot().loginGeneration).toBe(1);
    expect(ctrl.sessionSnapshot().tokenVersion).toBe(1);

    const coordinator = createWindowsLogoutCoordinator({
      getDaemon: () => ctrl,
      getSaved: () => saved,
      getLoginEpoch: () => loginEpoch,
      bumpLoginEpoch: () => { loginEpoch += 1; },
      getLastAuthoritativeSession: () => lastAuthoritativeSession,
      applyAuthoritativeSession: (snap, opts) => applyAuth(snap, opts),
      clearCredentialsAndResetWindow: async () => {
        saved = undefined;
        storageCleared += 1;
        navigatedToLogin += 1;
      },
    });

    // 1. `client:device-stop` succeeds and preserves `(loginGeneration=1, tokenVersion=1)` on `logged_out`!
    const stopRes = await coordinator.handleDeviceStop();
    expect(stopRes.skipped).toBe(false);
    expect(stopRes.loggedOut).toBe(true);
    expect(stopRes.loginGeneration).toBe(1);
    expect(stopRes.tokenVersion).toBe(1);
    expect(ctrl.sessionSnapshot().state).toBe("logged_out");
    expect(ctrl.sessionSnapshot().loginGeneration).toBe(1);
    expect(ctrl.sessionSnapshot().tokenVersion).toBe(1);

    // 2. Late stale V1 `active` event arriving after verified logout MUST be rejected by BOTH controller and applier!
    const lateV1Active = {
      state: "active",
      origin: "https://core.example.com",
      coreId: "core-r602",
      sessionId: "sess-r602",
      token: "tok-v1",
      loginGeneration: 1,
      tokenVersion: 1,
    };
    expect(ctrl.applySessionSnapshot(lateV1Active)).toBe(false);
    const lateApplyRes = await applyAuth(lateV1Active);
    expect(lateApplyRes.applied).toBe(false);

    // 3. Renderer calls `/api/auth/logout` then `client:forget-login` -> clears storage and returns to login page!
    coreLogoutCalls += 1;
    const forgetRes = await coordinator.handleForgetLogin();
    expect(coreLogoutCalls).toBe(1);
    expect(forgetRes.kept).toBe(false);
    expect(forgetRes.reason).toBe("explicit_logout");
    expect(storageCleared).toBe(1);
    expect(navigatedToLogin).toBe(1);
    expect(saved).toBeUndefined();
    expect(cookieWrites.length).toBeGreaterThanOrEqual(1);
  });

  it("aborts same-origin A->B Windows logout chain on skipped stopDevice and guards client:disconnect across mid-logout B login (S2.19)", async () => {
    const profileDir = makeTempDir("nex-s219-win-chain-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const daemonModule = await import("./desktop-daemon.ts");
    const ep = makeTestIpcEndpoint(profileDir, "s219-win");
    const sameOrigin = "https://same-core.example.com";
    const revokes: Array<Record<string, unknown>> = [];

    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: ep,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route, body, authToken) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          return tok === "tok-B"
            ? { authenticated: true, sessionId: "sess-B", coreId: "core-same", expiresAt: Date.now() + 3_600_000 }
            : { authenticated: true, sessionId: "sess-A", coreId: "core-same", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") return { sync: { coreId: "ws-same" }, devices: [] };
        if (route === "/api/devices") {
          return authToken === "tok-B"
            ? { deviceId: "dev-B", token: "dt-B", credentialId: "cred-B" }
            : { deviceId: "dev-A", token: "dt-A", credentialId: "cred-A" };
        }
        if (route === "/api/devices/revoke") {
          revokes.push(body as Record<string, unknown>);
          return { revoked: true };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();

    let saved: { origin: string; coreId: string; sessionId: string; token: string } | undefined;
    let loginEpoch = 1;
    let storageCleared = 0;
    let coreLogoutCalls = 0;
    const cookiesByOrigin = new Map<string, string>();
    const applier = createAuthoritativeSessionApplier({
      setSessionCookie: (o, t) => { cookiesByOrigin.set(o, t); },
      onCommit: (snap, nextOrigin) => {
        saved = { origin: nextOrigin, coreId: String(snap.coreId ?? ""), sessionId: String(snap.sessionId ?? ""), token: String(snap.token ?? "") };
      },
    });
    let lastAuthoritativeSession = { loginGeneration: 0, tokenVersion: 0 };
    const applyAuth = async (snap: Record<string, unknown>, opts?: { broadcast?: boolean }) => {
      const r = await applier.apply(snap, opts);
      lastAuthoritativeSession = applier.getLastVersion();
      return r;
    };

    const ctrl = new ClientDaemonController({
      daemonModule,
      profileDir,
      runtime: { runtimeDir: profileDir, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint: ep,
      inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }),
      onSessionChanged: (snap: Record<string, unknown>) => { void applyAuth(snap, { broadcast: true }); },
    });
    cleanups.push(() => ctrl.detach());
    expect(await ctrl.ensureConnected({ spawnIfNeeded: false })).not.toBeNull();
    const resA = await ctrl.setSession(
      { origin: sameOrigin, name: "PC", token: "tok-A", coreId: "core-same", sessionId: "sess-A", expiresAt: Date.now() + 3_600_000 },
      { interactive: true, isNewLogin: true },
    );
    await applyAuth(resA.session as Record<string, unknown>);
    await waitUntil(() => daemon.publicState().deviceId === "dev-A", 3_000, "s219-win A bind");

    // Part 1: Same-origin switch A -> B on Daemon while GUI controller disconnected with A sampled!
    ctrl.closeConnection();
    const cliB = new DaemonIpcClient({ endpoint: ep, platform: "linux", inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }) });
    cleanups.push(() => cliB.close());
    await cliB.connect();
    await cliB.call("set_session", {
      interactive: true,
      isNewLogin: true,
      expectedCommandSeq: daemon.locks.readDesiredState().commandSeq,
      session: { origin: sameOrigin, name: "PC", token: "tok-B", coreId: "core-same", sessionId: "sess-B", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemon.publicState().deviceId === "dev-B", 3_000, "s219-win B bind");

    const coordinator = createWindowsLogoutCoordinator({
      getDaemon: () => ctrl,
      getSaved: () => saved,
      getLoginEpoch: () => loginEpoch,
      bumpLoginEpoch: () => { loginEpoch += 1; },
      getLastAuthoritativeSession: () => lastAuthoritativeSession,
      applyAuthoritativeSession: (snap, opts) => applyAuth(snap, opts),
      clearCredentialsAndResetWindow: async () => {
        saved = undefined;
        cookiesByOrigin.clear();
        storageCleared += 1;
      },
    });

    const stopRes = await coordinator.handleDeviceStop();
    expect(stopRes.skipped).toBe(true);
    // Renderer contract (`auth.tsx`): when `stopRes.skipped === true`, abort immediately (ZERO `auth/logout`, ZERO `forgetLogin`)!
    if (!stopRes.skipped) {
      coreLogoutCalls += 1;
      await coordinator.handleForgetLogin();
    }
    expect(coreLogoutCalls).toBe(0);
    expect(storageCleared).toBe(0);
    expect(revokes).toEqual([]);
    expect(saved?.sessionId).toBe("sess-B");
    expect(saved?.token).toBe("tok-B");
    expect(cookiesByOrigin.get(sameOrigin)).toBe("tok-B");

    // Part 2: `client:disconnect` waiting on A's `/api/auth/logout` network request while B logs in concurrently ->
    //         MUST return `{ skipped: true }` and leave B's storage, cookies, and `saved` completely untouched!
    let coreLogoutEntered!: () => void;
    const coreLogoutEnteredPromise = new Promise<void>((r) => { coreLogoutEntered = r; });
    let releaseCoreLogout!: () => void;
    const coreLogoutGate = new Promise<void>((r) => { releaseCoreLogout = r; });
    let disconnectStorageCleared = 0;
    let disconnectEpoch = 10;
    let disconnectSaved: { origin: string; coreId: string; sessionId: string; token: string } | undefined = {
      origin: sameOrigin,
      coreId: "core-same",
      sessionId: "sess-A-disc",
      token: "tok-A-disc",
    };
    let disconnectVer = { loginGeneration: 1, tokenVersion: 1 };
    const disconnectCookies = new Map<string, string>([[sameOrigin, "tok-A-disc"]]);
    const disconnectCoord = createWindowsLogoutCoordinator({
      getDaemon: () => undefined,
      getLegacyDevice: () => ({ stop: async () => {} }),
      getSaved: () => disconnectSaved,
      getLoginEpoch: () => disconnectEpoch,
      bumpLoginEpoch: () => { disconnectEpoch += 1; },
      getLastAuthoritativeSession: () => disconnectVer,
      applyAuthoritativeSession: async () => ({ applied: true }),
      requestCoreLogout: async () => {
        coreLogoutEntered();
        await coreLogoutGate;
      },
      clearCredentialsAndResetWindow: async () => {
        disconnectSaved = undefined;
        disconnectCookies.clear();
        disconnectStorageCleared += 1;
      },
    });
    const discPromise = disconnectCoord.handleDisconnect();
    await coreLogoutEnteredPromise;
    // Account B logs in while A's `/api/auth/logout` is still in flight!
    disconnectEpoch += 1;
    disconnectVer = { loginGeneration: 2, tokenVersion: 1 };
    disconnectSaved = { origin: sameOrigin, coreId: "core-same", sessionId: "sess-B-disc", token: "tok-B-disc" };
    disconnectCookies.set(sameOrigin, "tok-B-disc");
    releaseCoreLogout();
    const discRes = await discPromise;
    expect(discRes.skipped).toBe(true);
    expect(disconnectStorageCleared).toBe(0);
    expect(disconnectSaved?.sessionId).toBe("sess-B-disc");
    expect(disconnectSaved?.token).toBe("tok-B-disc");
    expect(disconnectCookies.get(sameOrigin)).toBe("tok-B-disc");
  });

  it("classifies busy scanned terminal with nativeId only as herdr_address (no fake launchId, zero mis-kills) and settles on next verified HC list (S2.03)", async () => {
    const profileDir = makeTempDir("nex-s203-scanned-busy-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const wsHash = (await import("node:crypto")).createHash("sha256").update(JSON.stringify(["https://core.example.com", "c1", "workspace", "ws-scan"])).digest("hex");
    const nodeDir = path.join(profileDir, "devices", wsHash, "node");
    const fakeHc = new FakeHc();
    let hcListCalls = 0;
    const origList = fakeHc.list.bind(fakeHc);
    fakeHc.list = async (filter) => {
      hcListCalls += 1;
      return origList(filter);
    };
    let killCalls = 0;
    const origInterrupt = fakeHc.interrupt.bind(fakeHc);
    fakeHc.interrupt = async (addr) => {
      killCalls += 1;
      return origInterrupt(addr);
    };
    const makeBridge = (dir: string) =>
      new CliAgentBridge({
        dir,
        platform: "linux",
        hc: () => fakeHc,
        housekeeping: false,
        sweepHerdrCores: false,
        claudeDirs: [path.join(dir, "fixture-claude")],
        codexHomes: [path.join(dir, "fixture-codex")],
        zcodeHomes: [path.join(dir, "fixture-zcode")],
        agyDir: path.join(dir, "fixture-agy"),
        homedir: path.join(dir, "fixture-home"),
        resolveCli: async () => null,
        systemProxy: async () => ({}),
      });

    let liveBridge: CliAgentBridge | null = null;
    const ep = makeTestIpcEndpoint(profileDir, "s203-scan");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: ep,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "s1", coreId: "c1", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-scan" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-scan", token: "dt-scan", credentialId: "cred-scan" };
        return { ok: true };
      },
      createNode: (folder) => {
        const nd = path.join(folder, "node");
        mkdirSync(nd, { recursive: true });
        liveBridge = makeBridge(nd);
        liveBridge.setScope("https://core.example.com", "ws-scan", { deviceId: "dev-scan" });
        const scopeKey = liveBridge.getScopeKey();
        const scopeEpoch = (liveBridge as unknown as { scopeEpoch: number }).scopeEpoch;
        // Inject a scanned terminal with `nativeId` ONLY (`launchId: null`) AND an active busy lock on `claude:nat-busy`!
        const terminals = (liveBridge as unknown as { terminals: Map<string, Record<string, unknown>> }).terminals;
        terminals.set("herdr:scanned-busy-1", {
          address: "herdr:scanned-busy-1",
          engine: "claude",
          nativeId: "nat-busy",
          launchId: null,
          scopeKey,
        });
        const busyKey = `${scopeEpoch}:claude:nat-busy`;
        (liveBridge as unknown as { busyRefs: Set<string> }).busyRefs.add(busyKey);
        return makeTestDeviceNode({
          shutdownBehavior: async () => {
            const cliCleanup = await liveBridge!.stopAllOwned();
            await liveBridge!.detach();
            await liveBridge!.waitForClosed(5_000);
            return {
              verified: cliCleanup.failed.length === 0 && cliCleanup.unverified.length === 0,
              activeCallsAborted: 0,
              approvalsClosedGone: 0,
              cliCleanup,
              unverifiedCommands: [],
            };
          },
        });
      },
      createCleanupBridge: (dir) => makeBridge(dir),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint: ep, platform: "linux", inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }) });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-1", coreId: "c1", sessionId: "s1", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemon.publicState().deviceId === "dev-scan", 3_000, "s203-scan bind");

    // First stop hits busy lock on scanned terminal (no launchId): MUST record `herdr_address` (NOT `herdr_terminal`), ZERO mis-kills!
    const failStop = await daemon.executeStopIntent("stopped_by_user", { reason: "scanned_busy_first" });
    expect(failStop.verified).toBe(false);
    expect(killCalls).toBe(0);
    expect(fakeHc.killed).toEqual([]);
    expect(failStop.unverifiedTargets.some((u) => u.kind === "herdr_address" && u.id === "herdr:scanned-busy-1")).toBe(true);
    expect(failStop.unverifiedTargets.some((u) => u.kind === "herdr_terminal" && u.id === "claude:nat-busy")).toBe(false);
    expect(failStop.ledger.cleanupCompletedSeq).toBeLessThan(failStop.commandSeq);
    await daemon.releaseAndClose();

    // Restarted Daemon retry: busy cleared & real HC list returns empty (`hcListStatus === "verified"`): settles & advances seq!
    expect(existsSync(path.join(nodeDir, "cli-agents.db"))).toBe(true);
    const hcCallsBeforeRetry = hcListCalls;
    const retryDaemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s203-scan-retry"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: (dir) => makeBridge(dir),
    });
    cleanups.push(() => retryDaemon.releaseAndClose());
    const retryRes = await retryDaemon.start();
    expect(retryRes.mode).toBe("cleanup_only");
    expect(retryRes.verified).toBe(true);
    expect(hcListCalls).toBeGreaterThan(hcCallsBeforeRetry);
    expect(retryRes.ledger.unverifiedTargets).toEqual([]);
    expect(retryRes.ledger.cleanupCompletedSeq).toBe(retryRes.ledger.commandSeq);
  });

  it("drops Account A deferred version sync on Account B takeover, rejects older-gen recordActiveScope, and rejects session.bin missing version fields (S2.16)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    // 1. Account A (gen=1) rotates to V3 while `recordActiveScope` throws -> B logs in at gen=2/V1 ->
    //    real periodic tick runs -> ledger MUST remain (gen=2, ver=1) and restart recovers B/V1!
    const profileDir = makeTempDir("nex-s216-deferred-sync-");
    const ep = makeTestIpcEndpoint(profileDir, "s216-def");
    let refreshNum = 0;
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: ep,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route, body) => {
        if (route === "/api/session") {
          const tok = String((body as { token?: string })?.token ?? "");
          return tok === "tok-B-v1"
            ? { authenticated: true, sessionId: "sess-B", coreId: "core-B", expiresAt: Date.now() + 3_600_000 }
            : { authenticated: true, sessionId: "sess-A", coreId: "core-A", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-1", token: "dt-1", credentialId: "cred-1" };
        if (route.startsWith("/api/devices/binding")) return { status: "bound", credentialId: "cred-1" };
        if (route === "/api/auth/refresh") {
          refreshNum += 1;
          return {
            token: `tok-A-v${refreshNum + 1}`,
            sessionId: "sess-A",
            coreId: "core-A",
            expiresAt: Date.now() + 7_200_000 + refreshNum * 60_000,
          };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 40,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();
    const cli = new DaemonIpcClient({ endpoint: ep, platform: "linux", inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }) });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core-a.example.com", name: "PC", token: "tok-A-v1", coreId: "core-A", sessionId: "sess-A", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemon.publicState().deviceId === "dev-1", 3_000, "s216-def A bind");

    // Advance A to V2, then fail `recordActiveScope` on V3 so `pendingLedgerVersionSync` queues A/gen1/V3!
    await daemon.refreshSessionIfNeeded(true);
    expect(daemon.getSessionSnapshot().tokenVersion).toBe(2);
    const origRecordActive = daemon.locks.recordActiveScope.bind(daemon.locks);
    daemon.locks.recordActiveScope = (async () => {
      throw new DaemonLockError("io", "Simulated failure on A V3 ledger sync");
    }) as typeof daemon.locks.recordActiveScope;
    try {
      await daemon.refreshSessionIfNeeded(true);
    } finally {
      daemon.locks.recordActiveScope = origRecordActive;
    }
    expect(daemon.getSessionSnapshot().tokenVersion).toBe(3);

    // Account B logs in with gen=2, ver=1 -> periodic tick runs -> ledger MUST stay (gen=2, ver=1)!
    const bRes = (await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      expectedCommandSeq: daemon.locks.readDesiredState().commandSeq,
      session: { origin: "https://core-b.example.com", name: "PC", token: "tok-B-v1", coreId: "core-B", sessionId: "sess-B", expiresAt: Date.now() + 3_600_000 },
    })) as { accepted: boolean };
    expect(bRes.accepted).toBe(true);
    await new Promise((r) => setTimeout(r, 120));
    const ledgerAfterTick = daemon.locks.readDesiredState();
    expect(ledgerAfterTick.loginGeneration).toBe(2);
    expect(ledgerAfterTick.tokenVersion).toBe(1);

    // Direct `recordActiveScope` with stale older generation (gen=1, ver=9) MUST be rejected by ordered-pair guard!
    const rtLock = (daemon as unknown as { runtimeLock: Parameters<typeof daemon.locks.recordActiveScope>[0] }).runtimeLock;
    const rejectedScope = await daemon.locks.recordActiveScope(rtLock, { loginGeneration: 1, tokenVersion: 9, scopeKey: "stale-scope" });
    expect(rejectedScope.loginGeneration).toBe(2);
    expect(rejectedScope.tokenVersion).toBe(1);

    expect(daemon.getSessionSnapshot()).toMatchObject({ state: "active", sessionId: "sess-B", loginGeneration: 2, tokenVersion: 1 });
    await daemon.releaseAndClose();

    // Restart Daemon -> MUST restore Account B/V1 cleanly!
    const persistedSession = JSON.parse(safeStorage.decryptString(readFileSync(path.join(profileDir, "daemon", "session.bin"))));
    expect(persistedSession).toMatchObject({ version: 1, sessionId: "sess-B", loginGeneration: 2, tokenVersion: 1 });
    const daemonRestart = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s216-def-re"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: true, sessionId: "sess-B", coreId: "core-B", expiresAt: Date.now() + 3_600_000 };
        if (route === "/api/state") return { sync: { coreId: "ws-1" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-1", token: "dt-1", credentialId: "cred-1" };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemonRestart.releaseAndClose());
    const reStart = await daemonRestart.start();
    expect(reStart.mode).toBe("running");
    expect(daemonRestart.getSessionSnapshot().state).toBe("active");
    expect(daemonRestart.getSessionSnapshot().sessionId).toBe("sess-B");
    expect(daemonRestart.getSessionSnapshot().loginGeneration).toBe(2);
    expect(daemonRestart.getSessionSnapshot().tokenVersion).toBe(1);

    // 2. Standard `session.bin` missing `loginGeneration` or `tokenVersion` MUST be rejected!
    const missingVerDir = makeTempDir("nex-s216-missing-ver-");
    mkdirSync(path.join(missingVerDir, "daemon"), { recursive: true });
    const mvLocks = new ProfileLockManager(missingVerDir);
    await mvLocks.submitResumeActive({ loginGeneration: 2, tokenVersion: 2, interactiveUserAction: true });
    writeFileSync(
      path.join(missingVerDir, "daemon", "session.bin"),
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        sessionId: "sess-nover",
        coreId: "core-nover",
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-nover",
        expiresAt: Date.now() + 3_600_000,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const mvDaemon = new NexBotDesktopDaemon({
      profileDir: missingVerDir,
      safeStorage,
      ipcEndpoint: makeTestIpcEndpoint(missingVerDir, "s216-mv"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => mvDaemon.releaseAndClose());
    await mvDaemon.start();
    expect(mvDaemon.getSessionSnapshot().state).toBe("logged_out");
  });

  it("persists clearSessionTarget when online logout fails to unlink session.bin with EACCES and resolves prior session_clear on restart (S2.21)", async () => {
    const profileDir = makeTempDir("nex-s221-logout-eacces-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const sessionPath = path.join(profileDir, "daemon", "session.bin");
    const ep = makeTestIpcEndpoint(profileDir, "s221-lo");
    let revokedOnCore = false;

    const coreRequest: CoreRequestFn = async (_origin, route) => {
      if (route === "/api/session") return { authenticated: true, sessionId: "sess-lo", coreId: "core-lo", expiresAt: Date.now() + 3_600_000 };
      if (route === "/api/state") return { sync: { coreId: "ws-lo" }, devices: [] };
      if (route === "/api/devices") return { deviceId: "dev-lo", token: "dt-lo", credentialId: "cred-lo" };
      if (route === "/api/devices/revoke") {
        if (!revokedOnCore) {
          revokedOnCore = true;
          return { revoked: true };
        }
        return { revoked: false, reason: "already_revoked" };
      }
      return { ok: true };
    };

    const daemon1 = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: ep,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: coreRequest,
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({ setScope: () => {}, stopAllOwned: async () => ({ stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }), detach: async () => {}, waitForClosed: async () => true }) as unknown as CliAgentBridge,
      unlinkFile: (p) => {
        if (path.basename(p) === "session.bin") {
          throw Object.assign(new Error("EACCES: session.bin locked"), { code: "EACCES" });
        }
        unlinkSync(p);
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon1.releaseAndClose());
    await daemon1.start();
    const cli = new DaemonIpcClient({ endpoint: ep, platform: "linux", inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }) });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-lo", coreId: "core-lo", sessionId: "sess-lo", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => daemon1.publicState().deviceId === "dev-lo", 3_000, "s221-lo bind");

    // (a) Online `logout` confirms remote revoke, but unlinking `session.bin` throws `EACCES` ->
    //     MUST return `verified: false`, retain `session_clear`, and persist exact `clearSessionTarget` in ledger!
    const logoutFail = (await cli.call("logout")) as {
      verified: boolean;
      revoked?: boolean;
      unverifiedTargets: Array<{ kind: string; id: string }>;
      ledger: { clearSessionTarget?: { mode: string; sessionId?: string; loginGeneration?: number; tokenVersion?: number }; cleanupCompletedSeq: number; commandSeq: number };
    };
    expect(logoutFail.revoked).toBe(true);
    expect(logoutFail.verified).toBe(false);
    expect(existsSync(sessionPath)).toBe(true);
    expect(logoutFail.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin")).toBe(true);
    expect(logoutFail.ledger.clearSessionTarget?.mode).toBe("matching");
    expect(logoutFail.ledger.clearSessionTarget?.sessionId).toBe("sess-lo");
    expect(logoutFail.ledger.clearSessionTarget?.loginGeneration).toBe(1);
    expect(logoutFail.ledger.clearSessionTarget?.tokenVersion).toBe(1);
    expect(logoutFail.ledger.cleanupCompletedSeq).toBeLessThan(logoutFail.ledger.commandSeq);
    await daemon1.releaseAndClose();

    // (b) Restart Daemon with permission restored -> `runCleanupOnly` deletes `session.bin`, resolves prior
    //     `session_clear`, removes `clearSessionTarget`, and advances `cleanupCompletedSeq` to `commandSeq`!
    const daemon2 = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s221-lo-re"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: coreRequest,
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({ setScope: () => {}, stopAllOwned: async () => ({ stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }), detach: async () => {}, waitForClosed: async () => true }) as unknown as CliAgentBridge,
    });
    cleanups.push(() => daemon2.releaseAndClose());
    const recovered = await daemon2.start();
    expect(recovered.mode).toBe("cleanup_only");
    expect(recovered.verified).toBe(true);
    expect(existsSync(sessionPath)).toBe(false);
    expect(recovered.ledger.desiredState).toBe("logged_out");
    expect(recovered.ledger.cleanupOutcome).toBe("verified");
    expect(recovered.ledger.unverifiedTargets).toEqual([]);
    expect(recovered.ledger.clearSessionTarget).toBeUndefined();
    expect(recovered.ledger.cleanupCompletedSeq).toBe(recovered.ledger.commandSeq);
  });

  it("keeps session_clear & clearSessionTarget across repeated restart EACCES failures and resolves only once unlink succeeds, while preserving mismatch as unverified (S2.21)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const coreRequest: CoreRequestFn = async (_origin, route) => {
      if (route === "/api/session") return { authenticated: true, sessionId: "sess-rep", coreId: "core-rep", expiresAt: Date.now() + 3_600_000 };
      if (route === "/api/state") return { sync: { coreId: "ws-rep" }, devices: [] };
      if (route === "/api/devices") return { deviceId: "dev-rep", token: "dt-rep", credentialId: "cred-rep" };
      if (route === "/api/devices/revoke") return { revoked: false, reason: "already_revoked" };
      return { ok: true };
    };

    // (c) Repeated EACCES across restart -> MUST keep `session_clear` & `clearSessionTarget` until later recovery!
    const profileRep = makeTempDir("nex-s221-repeat-eacces-");
    const sessionRep = path.join(profileRep, "daemon", "session.bin");
    const epRep = makeTestIpcEndpoint(profileRep, "s221-rep1");
    const failUnlink = (p: string) => {
      if (path.basename(p) === "session.bin") {
        throw Object.assign(new Error("EACCES: still locked"), { code: "EACCES" });
      }
      unlinkSync(p);
    };
    const d1 = new NexBotDesktopDaemon({
      profileDir: profileRep,
      safeStorage,
      platform: "linux",
      ipcEndpoint: epRep,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: coreRequest,
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({ setScope: () => {}, stopAllOwned: async () => ({ stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }), detach: async () => {}, waitForClosed: async () => true }) as unknown as CliAgentBridge,
      unlinkFile: failUnlink,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => d1.releaseAndClose());
    await d1.start();
    const cli1 = new DaemonIpcClient({ endpoint: epRep, platform: "linux", inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }) });
    cleanups.push(() => cli1.close());
    await cli1.connect();
    await cli1.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: { origin: "https://core.example.com", name: "PC", token: "tok-rep", coreId: "core-rep", sessionId: "sess-rep", expiresAt: Date.now() + 3_600_000 },
    });
    await waitUntil(() => d1.publicState().deviceId === "dev-rep", 3_000, "s221-rep bind");
    const firstFail = (await cli1.call("logout")) as { verified: boolean; ledger: { commandSeq: number; cleanupCompletedSeq: number } };
    expect(firstFail.verified).toBe(false);
    expect(firstFail.ledger.cleanupCompletedSeq).toBeLessThan(firstFail.ledger.commandSeq);
    await d1.releaseAndClose();

    // Restart #1 STILL hits EACCES -> `session_clear` & `clearSessionTarget` MUST stay persisted and seq must NOT advance!
    const d2 = new NexBotDesktopDaemon({
      profileDir: profileRep,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileRep, "s221-rep2"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: coreRequest,
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({ setScope: () => {}, stopAllOwned: async () => ({ stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }), detach: async () => {}, waitForClosed: async () => true }) as unknown as CliAgentBridge,
      unlinkFile: failUnlink,
    });
    cleanups.push(() => d2.releaseAndClose());
    const secondFail = await d2.start();
    expect(secondFail.mode).toBe("cleanup_only");
    expect(secondFail.verified).toBe(false);
    expect(existsSync(sessionRep)).toBe(true);
    expect(secondFail.ledger.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin")).toBe(true);
    expect(secondFail.ledger.clearSessionTarget?.sessionId).toBe("sess-rep");
    expect(secondFail.ledger.cleanupCompletedSeq).toBeLessThan(secondFail.ledger.commandSeq);

    // Restart #2 with working unlink -> resolves `session_clear`, deletes file, and advances seq!
    const d3 = new NexBotDesktopDaemon({
      profileDir: profileRep,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileRep, "s221-rep3"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: coreRequest,
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({ setScope: () => {}, stopAllOwned: async () => ({ stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified" as const, runtimesStatus: "verified" as const }), detach: async () => {}, waitForClosed: async () => true }) as unknown as CliAgentBridge,
    });
    cleanups.push(() => d3.releaseAndClose());
    const thirdOk = await d3.start();
    expect(thirdOk.mode).toBe("cleanup_only");
    expect(thirdOk.verified).toBe(true);
    expect(existsSync(sessionRep)).toBe(false);
    expect(thirdOk.ledger.unverifiedTargets).toEqual([]);
    expect(thirdOk.ledger.clearSessionTarget).toBeUndefined();
    expect(thirdOk.ledger.cleanupCompletedSeq).toBe(thirdOk.ledger.commandSeq);

    // (d) Prior `session_clear` with disk identity mismatch -> NEVER deletes mismatched file AND keeps `session_clear` unverified!
    const mismatchDir = makeTempDir("nex-s221-prior-mismatch-");
    mkdirSync(path.join(mismatchDir, "daemon"), { recursive: true });
    const mismatchFile = path.join(mismatchDir, "daemon", "session.bin");
    writeFileSync(
      mismatchFile,
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        loginGeneration: 1,
        tokenVersion: 1,
        sessionId: "sess-other-keep",
        coreId: "core-other",
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-keep",
        expiresAt: Date.now() + 3_600_000,
        refreshCeiling: 0,
        updatedAt: Date.now(),
      })),
    );
    const mLocks = new ProfileLockManager(mismatchDir);
    const mStop = await mLocks.submitStopIntent({
      targetState: "stopped_by_user",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-orig",
        sessionId: "sess-orig",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "prior_clear_mismatch",
    });
    const mRt = await mLocks.acquireRuntimeLock();
    await mLocks.recordCleanupProgress(mRt, mStop.ledger.commandSeq, {
      phase: "partial_unknown",
      unverifiedTargets: [{ kind: "session_clear", id: "session.bin", reason: "EACCES" }],
      clearSessionTarget: mStop.ledger.clearSessionTarget,
      reason: "prior_clear_failed",
    });
    mRt.release();
    const dMis = new NexBotDesktopDaemon({
      profileDir: mismatchDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(mismatchDir, "s221-mis"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => dMis.releaseAndClose());
    const misRes = await dMis.start();
    expect(misRes.mode).toBe("cleanup_only");
    expect(misRes.verified).toBe(false);
    expect(existsSync(mismatchFile)).toBe(true);
    expect(misRes.ledger.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin")).toBe(true);
    expect(misRes.ledger.clearSessionTarget?.sessionId).toBe("sess-orig");
    expect(misRes.ledger.cleanupCompletedSeq).toBeLessThan(misRes.ledger.commandSeq);

    // (e) Prior `session_clear` when `session.bin` is already missing (`ENOENT`) -> resolves `session_clear` & advances seq!
    const missingDir = makeTempDir("nex-s221-prior-missing-");
    mkdirSync(path.join(missingDir, "daemon"), { recursive: true });
    const missLocks = new ProfileLockManager(missingDir);
    const missStop = await missLocks.submitStopIntent({
      targetState: "logged_out",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-miss",
        sessionId: "sess-miss",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "prior_clear_missing",
    });
    const missRt = await missLocks.acquireRuntimeLock();
    await missLocks.recordCleanupProgress(missRt, missStop.ledger.commandSeq, {
      phase: "partial_unknown",
      unverifiedTargets: [{ kind: "session_clear", id: "session.bin", reason: "EACCES" }],
      clearSessionTarget: missStop.ledger.clearSessionTarget,
      reason: "prior_clear_failed_missing",
    });
    missRt.release();
    const dMiss = new NexBotDesktopDaemon({
      profileDir: missingDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(missingDir, "s221-miss"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => dMiss.releaseAndClose());
    const missRes = await dMiss.start();
    expect(missRes.mode).toBe("cleanup_only");
    expect(missRes.verified).toBe(true);
    expect(missRes.ledger.desiredState).toBe("logged_out");
    expect(missRes.ledger.cleanupOutcome).toBe("verified");
    expect(missRes.ledger.unverifiedTargets).toEqual([]);
    expect(missRes.ledger.clearSessionTarget).toBeUndefined();
    expect(missRes.ledger.cleanupCompletedSeq).toBe(missRes.ledger.commandSeq);
  });

  it("clears matching legacy connection.bin when session.bin is missing and blocks start/resume_active revival (S2.21)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const profileDir = makeTempDir("nex-s221-legacy-clear-");
    mkdirSync(path.join(profileDir, "daemon"), { recursive: true });
    const legacyPath = path.join(profileDir, "connection.bin");
    const sessionPath = path.join(profileDir, "daemon", "session.bin");
    writeFileSync(
      legacyPath,
      safeStorage.encryptString(JSON.stringify({
        origin: "https://core.example.com",
        coreId: "core-leg",
        sessionId: "sess-leg",
        name: "PC",
        token: "tok-leg-1",
        expiresAt: Date.now() + 3_600_000,
      })),
    );
    const locks = new ProfileLockManager(profileDir);
    const stop = await locks.submitStopIntent({
      targetState: "logged_out",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-leg",
        sessionId: "sess-leg",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "clear_legacy_when_session_missing",
    });
    const rt = await locks.acquireRuntimeLock();
    await locks.recordCleanupProgress(rt, stop.ledger.commandSeq, {
      phase: "partial_unknown",
      unverifiedTargets: [{ kind: "session_clear", id: "session.bin", reason: "prior unlink EACCES" }],
      clearSessionTarget: stop.ledger.clearSessionTarget,
      reason: "prior_clear_failed",
    });
    rt.release();

    const dCleanup = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s221-leg-c"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: async () => ({ ok: true }),
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => dCleanup.releaseAndClose());
    const cleanRes = await dCleanup.start();
    expect(cleanRes.mode).toBe("cleanup_only");
    expect(cleanRes.verified).toBe(true);
    expect(existsSync(legacyPath)).toBe(false);
    expect(existsSync(sessionPath)).toBe(false);
    expect(cleanRes.ledger.desiredState).toBe("logged_out");
    expect(cleanRes.ledger.cleanupOutcome).toBe("verified");
    expect(cleanRes.ledger.unverifiedTargets).toEqual([]);
    expect(cleanRes.ledger.clearSessionTarget).toBeUndefined();
    expect(cleanRes.ledger.cleanupCompletedSeq).toBe(cleanRes.ledger.commandSeq);

    // Subsequent restart `start()` AND interactive `resume_active` MUST NOT revive the cleared legacy credential!
    const epRestart = makeTestIpcEndpoint(profileDir, "s221-leg-r");
    const dRestart = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: epRestart,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async () => ({ authenticated: true, sessionId: "sess-leg", coreId: "core-leg", expiresAt: Date.now() + 3_600_000 }),
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => dRestart.releaseAndClose());
    const reStart = await dRestart.start();
    expect(reStart.mode).toBe("running");
    expect(dRestart.getSessionSnapshot().state).toBe("logged_out");

    const cli = new DaemonIpcClient({ endpoint: epRestart, platform: "linux", inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }) });
    cleanups.push(() => cli.close());
    await cli.connect();
    const resumeRes = (await cli.call("resume_active", {
      interactive: true,
      autoRelaunch: false,
      expectedCommandSeq: dRestart.locks.readDesiredState().commandSeq,
    })) as { resumed: boolean; reason?: string };
    expect(resumeRes.resumed).toBe(false);
    expect(resumeRes.reason).toBe("no_valid_session");
    expect(dRestart.getSessionSnapshot().state).toBe("logged_out");
  });

  it("retains session_clear and clearSessionTarget when legacy connection.bin unlink fails with EACCES or is corrupt, then settles once fixed (S2.21)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    // Part 1: `session.bin` missing, matching `connection.bin` unlink throws `EACCES` -> keeps unknown until retry!
    const dirEacces = makeTempDir("nex-s221-legacy-eacces-");
    mkdirSync(path.join(dirEacces, "daemon"), { recursive: true });
    const legacyEacces = path.join(dirEacces, "connection.bin");
    const sessionEacces = path.join(dirEacces, "daemon", "session.bin");
    writeFileSync(
      legacyEacces,
      safeStorage.encryptString(JSON.stringify({
        origin: "https://core.example.com",
        coreId: "core-ea",
        sessionId: "sess-ea",
        name: "PC",
        token: "tok-ea",
        expiresAt: Date.now() + 3_600_000,
      })),
    );
    const locksEa = new ProfileLockManager(dirEacces);
    const stopEa = await locksEa.submitStopIntent({
      targetState: "logged_out",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-ea",
        sessionId: "sess-ea",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "clear_legacy_eacces",
    });
    const rtEa = await locksEa.acquireRuntimeLock();
    await locksEa.recordCleanupProgress(rtEa, stopEa.ledger.commandSeq, {
      phase: "partial_unknown",
      unverifiedTargets: [{ kind: "session_clear", id: "session.bin", reason: "prior failure" }],
      clearSessionTarget: stopEa.ledger.clearSessionTarget,
      reason: "prior_failed",
    });
    rtEa.release();

    const dEaFail = new NexBotDesktopDaemon({
      profileDir: dirEacces,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(dirEacces, "s221-lea1"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: async () => ({ ok: true }),
      createNode: () => makeTestDeviceNode(),
      unlinkFile: (p) => {
        if (path.basename(p) === "connection.bin") {
          throw Object.assign(new Error("EACCES: connection.bin locked"), { code: "EACCES" });
        }
        unlinkSync(p);
      },
    });
    cleanups.push(() => dEaFail.releaseAndClose());
    const eaFailRes = await dEaFail.start();
    expect(eaFailRes.mode).toBe("cleanup_only");
    expect(eaFailRes.verified).toBe(false);
    expect(existsSync(legacyEacces)).toBe(true);
    expect(existsSync(sessionEacces)).toBe(false);
    expect(eaFailRes.ledger.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin")).toBe(true);
    expect(eaFailRes.ledger.clearSessionTarget?.sessionId).toBe("sess-ea");
    expect(eaFailRes.ledger.cleanupCompletedSeq).toBeLessThan(eaFailRes.ledger.commandSeq);

    const dEaOk = new NexBotDesktopDaemon({
      profileDir: dirEacces,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(dirEacces, "s221-lea2"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: async () => ({ ok: true }),
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => dEaOk.releaseAndClose());
    const eaOkRes = await dEaOk.start();
    expect(eaOkRes.mode).toBe("cleanup_only");
    expect(eaOkRes.verified).toBe(true);
    expect(existsSync(legacyEacces)).toBe(false);
    expect(eaOkRes.ledger.unverifiedTargets).toEqual([]);
    expect(eaOkRes.ledger.clearSessionTarget).toBeUndefined();
    expect(eaOkRes.ledger.cleanupCompletedSeq).toBe(eaOkRes.ledger.commandSeq);

    // Part 2: `session.bin` missing, `connection.bin` corrupted/unreadable -> fail closed (`verified: false`)!
    const dirBad = makeTempDir("nex-s221-legacy-corrupt-");
    mkdirSync(path.join(dirBad, "daemon"), { recursive: true });
    writeFileSync(path.join(dirBad, "connection.bin"), Buffer.from("corrupted-legacy-blob"));
    const locksBad = new ProfileLockManager(dirBad);
    const stopBad = await locksBad.submitStopIntent({
      targetState: "logged_out",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-bad",
        sessionId: "sess-bad",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "clear_legacy_corrupt",
    });
    const rtBad = await locksBad.acquireRuntimeLock();
    await locksBad.recordCleanupProgress(rtBad, stopBad.ledger.commandSeq, {
      phase: "partial_unknown",
      unverifiedTargets: [{ kind: "session_clear", id: "session.bin", reason: "prior failure" }],
      clearSessionTarget: stopBad.ledger.clearSessionTarget,
      reason: "prior_failed",
    });
    rtBad.release();
    const dBad = new NexBotDesktopDaemon({
      profileDir: dirBad,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(dirBad, "s221-lbad"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: async () => ({ ok: true }),
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => dBad.releaseAndClose());
    const badRes = await dBad.start();
    expect(badRes.mode).toBe("cleanup_only");
    expect(badRes.verified).toBe(false);
    expect(existsSync(path.join(dirBad, "connection.bin"))).toBe(true);
    expect(badRes.ledger.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin")).toBe(true);
    expect(badRes.ledger.clearSessionTarget?.sessionId).toBe("sess-bad");
    expect(badRes.ledger.cleanupCompletedSeq).toBeLessThan(badRes.ledger.commandSeq);
  });

  it("never deletes Account B legacy connection.bin on identity mismatch when session.bin is missing and keeps prior session_clear unverified (S2.21)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const profileDir = makeTempDir("nex-s221-legacy-mismatch-b-");
    mkdirSync(path.join(profileDir, "daemon"), { recursive: true });
    const legacyBPath = path.join(profileDir, "connection.bin");
    const sessionPath = path.join(profileDir, "daemon", "session.bin");
    writeFileSync(
      legacyBPath,
      safeStorage.encryptString(JSON.stringify({
        origin: "https://core-b.example.com",
        coreId: "core-B",
        sessionId: "sess-B",
        name: "PC",
        token: "tok-B-keep",
        expiresAt: Date.now() + 3_600_000,
      })),
    );
    const locks = new ProfileLockManager(profileDir);
    const stop = await locks.submitStopIntent({
      targetState: "logged_out",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core-a.example.com",
        coreId: "core-A",
        sessionId: "sess-A",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "clear_a_legacy_vs_b",
    });
    const rt = await locks.acquireRuntimeLock();
    await locks.recordCleanupProgress(rt, stop.ledger.commandSeq, {
      phase: "partial_unknown",
      unverifiedTargets: [{ kind: "session_clear", id: "session.bin", reason: "prior EACCES on A" }],
      clearSessionTarget: stop.ledger.clearSessionTarget,
      reason: "prior_failed_a",
    });
    rt.release();

    let revokeCalls = 0;
    const dMis = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "s221-lmis"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      request: async (_origin, route) => {
        if (route === "/api/devices/revoke") revokeCalls += 1;
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => dMis.releaseAndClose());
    const misRes = await dMis.start();
    expect(misRes.mode).toBe("cleanup_only");
    expect(misRes.verified).toBe(false);
    expect(revokeCalls).toBe(0);
    expect(existsSync(legacyBPath)).toBe(true);
    expect(existsSync(sessionPath)).toBe(false);
    const keptB = JSON.parse(safeStorage.decryptString(readFileSync(legacyBPath))) as { sessionId?: string; token?: string };
    expect(keptB.sessionId).toBe("sess-B");
    expect(keptB.token).toBe("tok-B-keep");
    expect(misRes.ledger.unverifiedTargets.some((u) => u.kind === "session_clear" && u.id === "session.bin")).toBe(true);
    expect(misRes.ledger.clearSessionTarget?.sessionId).toBe("sess-A");
    expect(misRes.ledger.cleanupCompletedSeq).toBeLessThan(misRes.ledger.commandSeq);
  });

  it("enforces exact main-process install entry order across fresh --uninstall-stop, lost registry, corrupt lock, and normal GUI launch (S2.24)", () => {
    // (a) Brand-new never-opened install directly entering `uninstallStopMode: true`:
    //     MUST exit 0 immediately under registry lock with ZERO `registerInstallProfile`, ZERO `install-profiles.json`,
    //     ZERO `.initialized`, ZERO `NexBotClient/runtime` cache, and ZERO `verifyPackagedRuntimeBeforeImport` calls!
    const freshBase = makeTempDir("nex-s224-entry-fresh-");
    const freshInstall = path.join(freshBase, "install");
    const freshLocal = path.join(freshBase, "local");
    const freshProfile = path.join(freshBase, "AppData", "NexBotClient");
    mkdirSync(freshInstall, { recursive: true });
    let freshVerifyCalls = 0;
    const freshRes = resolveClientInstallEntry({
      uninstallStopMode: true,
      fixtureMode: false,
      isPackaged: true,
      installDir: freshInstall,
      profileDir: freshProfile,
      resourceRoot: freshInstall,
      version: "0.1.98",
      localAppData: freshLocal,
      verifyRuntime: () => {
        freshVerifyCalls += 1;
        throw new Error("verifyRuntime must NOT be called on unused clean install");
      },
    });
    expect(freshRes).toEqual({ action: "exit_clean_unused", exitCode: 0 });
    expect(freshVerifyCalls).toBe(0);
    const freshRegDir = path.join(freshLocal, "NexBotClient", "install-profiles");
    const freshRegEntries = existsSync(freshRegDir) ? readdirSync(freshRegDir) : [];
    expect(freshRegEntries.some((f) => f.endsWith(".json") || f.endsWith(".initialized"))).toBe(false);
    expect(existsSync(path.join(freshLocal, "NexBotClient", "runtime"))).toBe(false);

    // (b) Already-used install (`.initialized` OR `runtime/` OR profile `daemon/`) with deleted registry entering `uninstallStopMode: true`:
    //     MUST fail closed (`exit_failed`, exitCode 1) BEFORE staging runtime cache!
    const usedInitBase = makeTempDir("nex-s224-entry-used-init-");
    const usedInitInstall = path.join(usedInitBase, "install");
    const usedInitLocal = path.join(usedInitBase, "local");
    const usedInitProfile = path.join(usedInitBase, "AppData", "NexBotClient");
    registerInstallProfile({ installDir: usedInitInstall, profileDir: usedInitProfile, localAppData: usedInitLocal });
    const regDir = path.join(usedInitLocal, "NexBotClient", "install-profiles");
    const regJson = readdirSync(regDir).find((f) => f.endsWith(".json"))!;
    unlinkSync(path.join(regDir, regJson));
    let usedInitVerifyCalls = 0;
    const usedInitRes = resolveClientInstallEntry({
      uninstallStopMode: true,
      fixtureMode: false,
      isPackaged: true,
      installDir: usedInitInstall,
      profileDir: usedInitProfile,
      resourceRoot: usedInitInstall,
      version: "0.1.98",
      localAppData: usedInitLocal,
      verifyRuntime: () => {
        usedInitVerifyCalls += 1;
        throw new Error("verifyRuntime must not run when registry is missing on used install");
      },
    });
    expect(usedInitRes.action).toBe("exit_failed");
    expect(usedInitRes.action === "exit_failed" ? usedInitRes.exitCode : -1).toBe(1);
    expect(usedInitVerifyCalls).toBe(0);

    const usedStateBase = makeTempDir("nex-s224-entry-used-state-");
    const usedStateInstall = path.join(usedStateBase, "install");
    const usedStateLocal = path.join(usedStateBase, "local");
    const usedStateProfile = path.join(usedStateBase, "AppData", "NexBotClient");
    mkdirSync(path.join(usedStateProfile, "daemon"), { recursive: true });
    let usedStateVerifyCalls = 0;
    const usedStateRes = resolveClientInstallEntry({
      uninstallStopMode: true,
      fixtureMode: false,
      isPackaged: true,
      installDir: usedStateInstall,
      profileDir: usedStateProfile,
      resourceRoot: usedStateInstall,
      version: "0.1.98",
      localAppData: usedStateLocal,
      verifyRuntime: () => {
        usedStateVerifyCalls += 1;
        throw new Error("verifyRuntime must not run when daemon/ exists without registry");
      },
    });
    expect(usedStateRes.action).toBe("exit_failed");
    expect(usedStateRes.action === "exit_failed" ? usedStateRes.exitCode : -1).toBe(1);
    expect(usedStateVerifyCalls).toBe(0);

    // (c) Corrupt / unverifiable registry lock during `uninstallStopMode: true` -> MUST fail closed (`exit_failed`, exitCode 1)!
    const badLockBase = makeTempDir("nex-s224-entry-badlock-");
    const badLockInstall = path.join(badLockBase, "install");
    const badLockLocal = path.join(badLockBase, "local");
    const badLockProfile = path.join(badLockBase, "AppData", "NexBotClient");
    mkdirSync(badLockInstall, { recursive: true });
    // Pre-create corrupt lock file for this exact installDir hash (never stolen by age, S2.24)!
    registerInstallProfile({ installDir: badLockInstall, profileDir: badLockProfile, localAppData: badLockLocal });
    const badLockRegDir = path.join(badLockLocal, "NexBotClient", "install-profiles");
    const badLockRegJson = readdirSync(badLockRegDir).find((f) => f.endsWith(".json"))!;
    unlinkSync(path.join(badLockRegDir, badLockRegJson));
    unlinkSync(path.join(badLockRegDir, `${badLockRegJson}.initialized`));
    writeFileSync(path.join(badLockRegDir, `${badLockRegJson}.lock`), "{corrupt-lock-unverifiable");
    let badLockVerifyCalls = 0;
    const badLockRes = resolveClientInstallEntry({
      uninstallStopMode: true,
      fixtureMode: false,
      isPackaged: true,
      installDir: badLockInstall,
      profileDir: badLockProfile,
      resourceRoot: badLockInstall,
      version: "0.1.98",
      localAppData: badLockLocal,
      lockTimeoutMs: 80,
      verifyRuntime: () => {
        badLockVerifyCalls += 1;
        throw new Error("verifyRuntime must not run when registry lock is unverifiable");
      },
    });
    expect(badLockRes.action).toBe("exit_failed");
    expect(badLockRes.action === "exit_failed" ? badLockRes.exitCode : -1).toBe(1);
    expect(badLockVerifyCalls).toBe(0);

    // (d) Normal GUI first launch (`uninstallStopMode: false`): MUST register profile BEFORE staging runtime cache,
    //     so `listInstallProfilesStrict` returns `ok: true` without false `incomplete: true`!
    const guiBase = makeTempDir("nex-s224-entry-gui-");
    const guiInstall = path.join(guiBase, "install");
    const guiLocal = path.join(guiBase, "local");
    const guiProfile = path.join(guiBase, "AppData", "NexBotClient");
    mkdirSync(guiInstall, { recursive: true });
    const callOrder: string[] = [];
    const guiRes = resolveClientInstallEntry({
      uninstallStopMode: false,
      fixtureMode: false,
      isPackaged: true,
      installDir: guiInstall,
      profileDir: guiProfile,
      resourceRoot: guiInstall,
      version: "0.1.98",
      localAppData: guiLocal,
      verifyRuntime: () => {
        // Registry MUST already be written cleanly BEFORE `verifyRuntime` stages `NexBotClient/runtime`!
        const listedBeforeStage = listInstallProfilesStrict({
          installDir: guiInstall,
          localAppData: guiLocal,
          fallbackProfileDir: guiProfile,
        });
        expect(listedBeforeStage.ok).toBe(true);
        callOrder.push("registered_before_verify");
        mkdirSync(path.join(guiLocal, "NexBotClient", "runtime", "v0.1.98"), { recursive: true });
        writeFileSync(path.join(guiLocal, "NexBotClient", "runtime", "v0.1.98", "desktop-daemon.js"), "// stub");
        callOrder.push("runtime_staged");
        return {
          runtimeDir: path.join(guiLocal, "NexBotClient", "runtime", "v0.1.98"),
          nodePath: process.execPath,
          daemonScript: path.join(guiLocal, "NexBotClient", "runtime", "v0.1.98", "desktop-daemon.js"),
          rootDigest: "abc",
          manifestSigned: false,
        };
      },
    });
    expect(guiRes.action).toBe("start_gui");
    expect(callOrder).toEqual(["registered_before_verify", "runtime_staged"]);
    expect(
      listInstallProfilesStrict({
        installDir: guiInstall,
        localAppData: guiLocal,
        fallbackProfileDir: guiProfile,
      }).ok,
    ).toBe(true);
  });

  it("exits immediately without starting IPC or DCP connect in restricted --cleanup-only mode, including superseded conditional stops (S3.46)", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    // (a) Pending conditional stop superseded by newer valid V2 session on disk:
    //     `cleanupOnly: true` cancels the stale conditional stop, releases `runtime.lock`, and exits cleanly
    //     with ZERO IPC listener, ZERO `createNode` / `enqueueConnect()`, and ZERO Core HTTP requests!
    const dirSuperseded = makeTempDir("nex-s346-cleanup-superseded-");
    mkdirSync(path.join(dirSuperseded, "daemon"), { recursive: true });
    writeFileSync(
      path.join(dirSuperseded, "daemon", "session.bin"),
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        origin: "https://core.example.com",
        coreId: "core-1",
        sessionId: "sess-1",
        name: "Mac",
        token: "tok-v2-valid",
        expiresAt: Date.now() + 3_600_000,
        loginGeneration: 1,
        tokenVersion: 2,
      })),
    );
    const locksSup = new ProfileLockManager(dirSuperseded);
    await locksSup.submitStopIntent({
      targetState: "stopped_by_user",
      stopCondition: {
        origin: "https://core.example.com",
        coreId: "core-1",
        sessionId: "sess-1",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "stale_v1_conditional_stop",
    });

    const supEndpoint = makeTestIpcEndpoint(dirSuperseded, "s346-sup");
    let supCreateNodeCalls = 0;
    let supRequestCalls = 0;
    const dSup = new NexBotDesktopDaemon({
      profileDir: dirSuperseded,
      safeStorage,
      platform: "linux",
      ipcEndpoint: supEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      cleanupOnly: true,
      request: async () => {
        supRequestCalls += 1;
        return { ok: true };
      },
      createNode: () => {
        supCreateNodeCalls += 1;
        return makeTestDeviceNode();
      },
    });
    cleanups.push(() => dSup.releaseAndClose());

    const supRes = await dSup.start();
    expect(supRes.mode).toBe("cleanup_only");
    expect(supRes.verified).toBe(true);
    expect(supRes.ledger.desiredState).toBe("active");
    expect(supCreateNodeCalls).toBe(0);
    expect(supRequestCalls).toBe(0);
    expect(existsSync(supEndpoint)).toBe(false);
    expect((await locksSup.inspectRuntimeLock()).active).toBe(false);

    // (b) Normal pending logout cleanup in `cleanupOnly: true`:
    //     deletes matching `session.bin`, verifies cleanup, releases `runtime.lock`, ZERO IPC/DCP!
    const dirNormal = makeTempDir("nex-s346-cleanup-normal-");
    mkdirSync(path.join(dirNormal, "daemon"), { recursive: true });
    const normSessionPath = path.join(dirNormal, "daemon", "session.bin");
    writeFileSync(
      normSessionPath,
      safeStorage.encryptString(JSON.stringify({
        version: 1,
        origin: "https://core.example.com",
        coreId: "core-2",
        sessionId: "sess-2",
        name: "Mac",
        token: "tok-clear",
        expiresAt: Date.now() + 3_600_000,
        loginGeneration: 1,
        tokenVersion: 1,
      })),
    );
    const locksNorm = new ProfileLockManager(dirNormal);
    await locksNorm.submitStopIntent({
      targetState: "logged_out",
      clearSessionTarget: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-2",
        sessionId: "sess-2",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "normal_logout_cleanup",
    });

    const normEndpoint = makeTestIpcEndpoint(dirNormal, "s346-norm");
    let normCreateNodeCalls = 0;
    const dNorm = new NexBotDesktopDaemon({
      profileDir: dirNormal,
      safeStorage,
      platform: "linux",
      ipcEndpoint: normEndpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      cleanupOnly: true,
      request: async () => ({ ok: true }),
      createNode: () => {
        normCreateNodeCalls += 1;
        return makeTestDeviceNode();
      },
    });
    cleanups.push(() => dNorm.releaseAndClose());

    const normRes = await dNorm.start();
    expect(normRes.mode).toBe("cleanup_only");
    expect(normRes.verified).toBe(true);
    expect(existsSync(normSessionPath)).toBe(false);
    expect(normRes.ledger.cleanupCompletedSeq).toBe(normRes.ledger.commandSeq);
    expect(normCreateNodeCalls).toBe(0);
    expect(existsSync(normEndpoint)).toBe(false);
    expect((await locksNorm.inspectRuntimeLock()).active).toBe(false);
  });

  it("recovers unscoped stopped_by_user cleanup deadlock only on interactive resume while keeping autoRelaunch and logged_out fail-closed", async () => {
    const profileDir = makeTempDir("nex-unscoped-deadlock-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    for (const [slug, coreId, devId] of [
      ["ws-1", "core-ws-1", "dev-1"],
      ["ws-2", "core-ws-2", "dev-2"],
    ] as const) {
      const wsDir = path.join(profileDir, "devices", slug);
      const nodeDir = path.join(wsDir, "node");
      mkdirSync(nodeDir, { recursive: true });
      writeFileSync(path.join(nodeDir, "cli-agents.db"), "local-state");
      writeFileSync(
        path.join(wsDir, "binding.bin"),
        safeStorage.encryptString(
          JSON.stringify({
            deviceId: devId,
            token: `tok-${devId}`,
            origin: "https://core.example.com",
            workspaceCoreId: coreId,
            credentialId: `cred-${devId}`,
          }),
        ),
      );
    }

    const locks = new ProfileLockManager(profileDir);
    await locks.submitStopIntent({
      targetState: "stopped_by_user",
      reason: "gui_stop_all_ipc_offline",
    });

    const cleanupDaemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "unscoped-deadlock"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      cleanupOnly: true,
      createNode: () => makeTestDeviceNode(),
    });
    cleanups.push(() => cleanupDaemon.releaseAndClose());

    const res = await cleanupDaemon.start();
    expect(res.mode).toBe("cleanup_only");
    expect(res.verified).toBe(false);
    expect(res.ledger.cleanupOutcome).toBe("partial_unknown");
    expect(res.ledger.unverifiedTargets).toHaveLength(2);
    expect(
      res.ledger.unverifiedTargets.every(
        (u) => u.kind === "scope_unverifiable" && u.reason === UNSCOPED_STOP_LEDGER_REASON,
      ),
    ).toBe(true);
    expect(isUnscopedUserStopDeadlock(res.ledger)).toBe(true);

    // Non-interactive and --auto-relaunch MUST remain blocked (R03).
    const autoRes = await locks.submitResumeActive({
      loginGeneration: 0,
      tokenVersion: 0,
      interactiveUserAction: false,
      autoRelaunch: true,
      expectedCommandSeq: res.ledger.commandSeq,
    });
    expect(autoRes.resumed).toBe(false);
    expect(autoRes.reason).toBe("cleanup_pending");

    const interactiveAutoRes = await locks.submitResumeActive({
      loginGeneration: 0,
      tokenVersion: 0,
      interactiveUserAction: true,
      autoRelaunch: true,
      expectedCommandSeq: res.ledger.commandSeq,
    });
    expect(interactiveAutoRes.resumed).toBe(false);
    expect(interactiveAutoRes.reason).toBe("cleanup_pending");

    // Stale expectedCommandSeq still fails closed (S2.16).
    const staleSeqRes = await locks.submitResumeActive({
      loginGeneration: 0,
      tokenVersion: 0,
      interactiveUserAction: true,
      autoRelaunch: false,
      expectedCommandSeq: res.ledger.commandSeq - 1,
    });
    expect(staleSeqRes.resumed).toBe(false);
    expect(staleSeqRes.reason).toBe("stop_preempted");

    // Predicate strictly rejects logged_out, revoked, scoped ledgers, pendingCleanup, clearSessionTarget, and symlink rejections.
    expect(isUnscopedUserStopDeadlock({ ...res.ledger, targetStopState: "logged_out" })).toBe(false);
    expect(isUnscopedUserStopDeadlock({ ...res.ledger, targetStopState: "revoked" })).toBe(false);
    expect(isUnscopedUserStopDeadlock({ ...res.ledger, scopeKey: "scope-known" })).toBe(false);
    expect(isUnscopedUserStopDeadlock({ ...res.ledger, clearSessionTarget: { mode: "all" } })).toBe(false);
    expect(
      isUnscopedUserStopDeadlock({
        ...res.ledger,
        unverifiedTargets: [{ kind: "scope_unverifiable", id: "x", reason: "symlink rejected in devices directory" }],
      }),
    ).toBe(false);

    // Explicit interactive non-autoRelaunch launch recovers cleanly without artificially bumping tokenVersion.
    const resumed = await locks.submitResumeActive({
      loginGeneration: 0,
      tokenVersion: 0,
      interactiveUserAction: true,
      autoRelaunch: false,
      expectedCommandSeq: res.ledger.commandSeq,
      reason: "interactive_resume_unscoped_stop_deadlock",
    });
    expect(resumed.resumed).toBe(true);
    expect(resumed.ledger.desiredState).toBe("active");
    expect(resumed.ledger.commandSeq).toBe(res.ledger.commandSeq + 1);
    expect(resumed.ledger.cleanupCompletedSeq).toBe(resumed.ledger.commandSeq);
    expect(resumed.ledger.tokenVersion).toBe(0);
    expect(resumed.ledger.unverifiedTargets).toEqual([]);
    expect(needsCleanupOnly(resumed.ledger)).toBe(false);

    // Unscoped stop deadlock AFTER a completed session-clear receipt (e.g. new session invalidated before binding
    // while older workspace dirs exist): GUI returns to login, manual interactive re-login MUST recover cleanly
    // while stale/mismatched receipts, autoRelaunch, and real unverified targets stay fail-closed!
    const reloginDir = makeTempDir("nex-unscoped-clear-relogin-");
    for (const [slug, coreId, devId, oldSess] of [
      ["ws-old-1", "core-old-1", "dev-old-1", "sess-old-1"],
      ["ws-old-2", "core-old-2", "dev-old-2", "sess-old-2"],
    ] as const) {
      const wsDir = path.join(reloginDir, "devices", slug);
      const nodeDir = path.join(wsDir, "node");
      mkdirSync(nodeDir, { recursive: true });
      writeFileSync(path.join(nodeDir, "cli-agents.db"), "local-state");
      writeFileSync(
        path.join(wsDir, "binding.bin"),
        safeStorage.encryptString(
          JSON.stringify({
            deviceId: devId,
            token: `tok-${devId}`,
            origin: "https://core.example.com",
            workspaceCoreId: coreId,
            sessionId: oldSess,
            credentialId: `cred-${devId}`,
          }),
        ),
      );
    }

    let reloginAuthOk = true;
    let reloginStateOk = false;
    let reloginStateAttempted = false;
    const epRelogin1 = makeTestIpcEndpoint(reloginDir, "unscoped-relogin-1");
    const dRelogin1 = new NexBotDesktopDaemon({
      profileDir: reloginDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: epRelogin1,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          if (!reloginAuthOk) throw Object.assign(new Error("Unauthorized"), { status: 401 });
          return { authenticated: true, sessionId: "sess-unscoped-new", coreId: "core-new", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") {
          reloginStateAttempted = true;
          if (!reloginStateOk) throw new Error("transient network error before binding");
          return { sync: { coreId: "ws-new" }, devices: [] };
        }
        if (route === "/api/devices") return { deviceId: "dev-new", token: "dt-new", credentialId: "cred-new" };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => dRelogin1.releaseAndClose());
    await dRelogin1.start();

    const daemonModule = await import("./desktop-daemon.ts");
    const ctrl1 = new ClientDaemonController({
      daemonModule,
      profileDir: reloginDir,
      runtime: { runtimeDir: reloginDir, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint: epRelogin1,
      // Match the synthetic server peer just as the daemon verifies the synthetic client above.
      inspectServerSocket: () => ({ pid: process.pid, uid: 1000 }),
    });
    cleanups.push(() => ctrl1.detach());
    await ctrl1.ensureConnected({ spawnIfNeeded: false });
    await ctrl1.setSession(
      {
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-unscoped-new",
        coreId: "core-new",
        sessionId: "sess-unscoped-new",
        expiresAt: Date.now() + 3_600_000,
      },
      { interactive: true, isNewLogin: true },
    );
    await waitUntil(() => reloginStateAttempted, 3_000, "connect attempted before binding");
    expect(dRelogin1.locks.readDesiredState().scopeKey).toBeNull();

    // New session gets 401 BEFORE binding -> handleForgetLogin clears session.bin, records clearedSessionReceipt,
    // leaves ONLY UNSCOPED_STOP_LEDGER_REASON, exits Daemon, and returns GUI to login page.
    let reloginCleared = 0;
    const forgetCoord = createWindowsLogoutCoordinator({
      getDaemon: () => ctrl1,
      getSaved: () => ({
        origin: "https://core.example.com",
        coreId: "core-new",
        sessionId: "sess-unscoped-new",
        token: "tok-unscoped-new",
      }),
      getLoginEpoch: () => 1,
      bumpLoginEpoch: () => {},
      getLastAuthoritativeSession: () => ({ loginGeneration: 1, tokenVersion: 1 }),
      applyAuthoritativeSession: async () => ({ applied: true }),
      clearCredentialsAndResetWindow: async () => {
        reloginCleared += 1;
      },
    });
    reloginAuthOk = false;
    const forgetAfterUnscoped = await forgetCoord.handleForgetLogin();
    expect(forgetAfterUnscoped).toEqual({ kept: false, reason: "session_cleared_cleanup_unverified" });
    expect(reloginCleared).toBe(1);
    await waitUntil(async () => !(await dRelogin1.locks.inspectRuntimeLock()).active, 3_000, "relogin daemon exited");

    const ledgerWithReceipt = dRelogin1.locks.readDesiredState();
    expect(ledgerWithReceipt.scopeKey).toBeNull();
    expect(ledgerWithReceipt.clearSessionTarget).toBeUndefined();
    expect(ledgerWithReceipt.clearedSessionReceipt?.commandSeq).toBe(ledgerWithReceipt.commandSeq);
    expect(isUnscopedUserStopDeadlock(ledgerWithReceipt)).toBe(true);

    // Stale receipt commandSeq, pending clearSessionTarget, and real unverified targets MUST still be rejected!
    expect(
      isUnscopedUserStopDeadlock({
        ...ledgerWithReceipt,
        clearedSessionReceipt: {
          commandSeq: ledgerWithReceipt.commandSeq - 1,
          target: ledgerWithReceipt.clearedSessionReceipt!.target,
        },
      }),
    ).toBe(false);
    expect(isUnscopedUserStopDeadlock({ ...ledgerWithReceipt, clearSessionTarget: { mode: "all" } })).toBe(false);
    expect(
      isUnscopedUserStopDeadlock({
        ...ledgerWithReceipt,
        unverifiedTargets: [{ kind: "herdr_terminal", id: "t-real", reason: "alive" }],
      }),
    ).toBe(false);

    // Non-interactive / autoRelaunch stays blocked even with a valid completed receipt.
    const reloginLocks = new ProfileLockManager(reloginDir);
    const blockedAuto = await reloginLocks.submitResumeActive({
      loginGeneration: ledgerWithReceipt.loginGeneration,
      tokenVersion: ledgerWithReceipt.tokenVersion,
      interactiveUserAction: true,
      autoRelaunch: true,
      expectedCommandSeq: ledgerWithReceipt.commandSeq,
    });
    expect(blockedAuto.resumed).toBe(false);
    expect(blockedAuto.reason).toBe("cleanup_pending");

    // Manual interactive re-login clears the unscoped deadlock and launches a fresh running Daemon accepting set_session!
    const recoveredLedger = await (
      ctrl1 as unknown as {
        tryClearUnscopedUserStopDeadlock(ledger: unknown): Promise<{ desiredState: string; commandSeq: number; clearedSessionReceipt?: unknown } | null>;
      }
    ).tryClearUnscopedUserStopDeadlock(ledgerWithReceipt);
    expect(recoveredLedger).not.toBeNull();
    expect(recoveredLedger?.desiredState).toBe("active");
    expect(recoveredLedger?.clearedSessionReceipt).toBeUndefined();
    expect(needsCleanupOnly(reloginLocks.readDesiredState())).toBe(false);

    reloginAuthOk = true;
    reloginStateOk = true;
    const epRelogin2 = makeTestIpcEndpoint(reloginDir, "unscoped-relogin-2");
    const dRelogin2 = new NexBotDesktopDaemon({
      profileDir: reloginDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: epRelogin2,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          return { authenticated: true, sessionId: "sess-manual-relogin", coreId: "core-new", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") return { sync: { coreId: "ws-new" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-relogin", token: "dt-relogin", credentialId: "cred-relogin" };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => dRelogin2.releaseAndClose());
    const restarted = await dRelogin2.start();
    expect(restarted.mode).toBe("running");

    const cliRelogin2 = new DaemonIpcClient({ endpoint: epRelogin2, platform: "linux" });
    cleanups.push(() => cliRelogin2.close());
    await cliRelogin2.connect();
    await cliRelogin2.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: {
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-manual-relogin",
        coreId: "core-new",
        sessionId: "sess-manual-relogin",
        expiresAt: Date.now() + 3_600_000,
      },
    });
    await waitUntil(() => dRelogin2.publicState().deviceId === "dev-relogin", 3_000, "manual relogin bound");
    expect(dRelogin2.getSessionSnapshot().state).toBe("active");
  });

  it("derives targetScopeKey from a uniquely matching verified binding sessionId when stop ledger lacks scopeKey", async () => {
    const profileDir = makeTempDir("nex-unscoped-session-fallback-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    for (const [slug, coreId, devId, sessionId] of [
      ["ws-a", "core-ws-a", "dev-a", "sess-a"],
      ["ws-b", "core-ws-b", "dev-b", "sess-b"],
    ] as const) {
      const wsDir = path.join(profileDir, "devices", slug);
      const nodeDir = path.join(wsDir, "node");
      mkdirSync(nodeDir, { recursive: true });
      writeFileSync(path.join(nodeDir, "cli-agents.db"), "local-state");
      writeFileSync(
        path.join(wsDir, "binding.bin"),
        safeStorage.encryptString(
          JSON.stringify({
            deviceId: devId,
            token: `tok-${devId}`,
            origin: "https://core.example.com",
            workspaceCoreId: coreId,
            sessionId,
            credentialId: `cred-${devId}`,
          }),
        ),
      );
    }

    const locks = new ProfileLockManager(profileDir);
    await locks.submitStopIntent({
      targetState: "stopped_by_user",
      stopCondition: {
        origin: "https://core.example.com",
        coreId: "core-ws-a",
        sessionId: "sess-a",
        loginGeneration: 1,
        tokenVersion: 1,
      },
      reason: "offline_stop_before_scope_recorded",
    });

    const observedScopes: Array<{ origin: string; workspaceCoreId: string; deviceId?: string }> = [];
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: makeTestIpcEndpoint(profileDir, "session-fallback"),
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      cleanupOnly: true,
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: (origin: string, workspaceCoreId: string, extra?: { deviceId?: string }) => {
            observedScopes.push({ origin, workspaceCoreId, deviceId: extra?.deviceId });
          },
          stopAllOwned: async () => ({
            stopped: [],
            alreadyExited: [],
            skipped: [],
            failed: [],
            unverified: [],
            hcListStatus: "verified" as const,
            runtimesStatus: "verified" as const,
          }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
    });
    cleanups.push(() => daemon.releaseAndClose());

    const started = await daemon.start();
    expect(started.mode).toBe("cleanup_only");
    expect(started.verified).toBe(true);
    expect(started.ledger.desiredState).toBe("stopped_by_user");
    expect(started.ledger.cleanupOutcome).toBe("verified");
    expect(needsCleanupOnly(started.ledger)).toBe(false);
    // ONLY account A was cleaned; account B was untouched (S2.02).
    expect(observedScopes).toEqual([
      { origin: "https://core.example.com", workspaceCoreId: "core-ws-a", deviceId: "dev-a" },
    ]);
  });
});

describe("Native collaboration runtime option wiring", () => {
  it("passes nativeNex: true with or without agentEnv on real online connect, preserves user cliAgents toggle, and isolates fixtureMode", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    const runOnlineCase = async (caseOpts: {
      name: string;
      origin: string;
      deviceId: string;
      agentEnv?: NodeJS.ProcessEnv;
      fixtureMode?: boolean;
    }) => {
      const profileDir = makeTempDir(`nex-native-online-${caseOpts.name}-`);
      const endpoint = makeTestIpcEndpoint(profileDir, `native-${caseOpts.name}`);
      const capturedOptions: Array<Record<string, unknown> | undefined> = [];
      const tn = makeTestDeviceNode();
      const daemon = new NexBotDesktopDaemon({
        profileDir,
        safeStorage,
        platform: "linux",
        ipcEndpoint: endpoint,
        ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
        inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
        ...(caseOpts.agentEnv ? { agentEnv: caseOpts.agentEnv } : {}),
        ...(caseOpts.fixtureMode !== undefined ? { fixtureMode: caseOpts.fixtureMode } : {}),
        request: async (_origin, route) => {
          if (route === "/api/session") {
            return { authenticated: true, sessionId: `sess-${caseOpts.name}`, coreId: "core-1", expiresAt: Date.now() + 3_600_000 };
          }
          if (route === "/api/state") return { sync: { coreId: `ws-${caseOpts.name}` }, devices: [] };
          if (route === "/api/devices") return { deviceId: caseOpts.deviceId, token: `dt-${caseOpts.name}`, credentialId: `cred-${caseOpts.name}` };
          return { ok: true };
        },
        createNode: (_dir, _key, _changed, _origin, options) => {
          capturedOptions.push(options as Record<string, unknown> | undefined);
          return tn;
        },
        tickIntervalMs: 60_000,
      });
      cleanups.push(() => daemon.releaseAndClose());
      await daemon.start();
      const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
      cleanups.push(() => cli.close());
      await cli.connect();
      await cli.call("set_session", {
        interactive: true,
        isNewLogin: true,
        session: {
          origin: caseOpts.origin,
          name: "PC",
          token: `tok-${caseOpts.name}`,
          coreId: "core-1",
          sessionId: `sess-${caseOpts.name}`,
          expiresAt: Date.now() + 3_600_000,
        },
      });
      await waitUntil(
        async () => ((await cli.call("get_state")) as { deviceId?: string }).deviceId === caseOpts.deviceId,
        3_000,
        `native online bind (${caseOpts.name})`,
      );
      return { cli, tn, capturedOptions };
    };

    const noEnv = await runOnlineCase({
      name: "noenv",
      origin: "https://core.example.com",
      deviceId: "dev-noenv",
    });
    expect(noEnv.capturedOptions).toHaveLength(1);
    expect(noEnv.capturedOptions[0]?.cliAgents).toEqual({ nativeNex: true });
    expect(noEnv.capturedOptions[0]?.fixtureMode).toBe(false);
    expect(noEnv.tn.configured).toHaveLength(1);
    expect(noEnv.tn.configured[0]?.cliAgents).toBe(true);

    // User disabling Agent sessions keeps existing toggle semantics without recreating the node.
    await noEnv.cli.call("set_cli_agents", { enabled: false });
    expect(noEnv.capturedOptions).toHaveLength(1);
    expect(noEnv.tn.configured).toHaveLength(2);
    expect(noEnv.tn.configured[1]?.cliAgents).toBe(false);

    const mockEnv: NodeJS.ProcessEnv = { NEX_TEST_PATH: "/mock/bin" };
    const withEnv = await runOnlineCase({
      name: "withenv",
      origin: "https://core.example.com",
      deviceId: "dev-withenv",
      agentEnv: mockEnv,
    });
    expect(withEnv.capturedOptions).toHaveLength(1);
    expect(withEnv.capturedOptions[0]?.cliAgents).toEqual({ env: mockEnv, nativeNex: true });
    expect(withEnv.capturedOptions[0]?.fixtureMode).toBe(false);

    const fixture = await runOnlineCase({
      name: "fixture",
      origin: "http://127.0.0.1:8799",
      deviceId: "dev-fixture",
      agentEnv: mockEnv,
      fixtureMode: true,
    });
    expect(fixture.capturedOptions).toHaveLength(1);
    expect(fixture.capturedOptions[0]?.cliAgents).toBe(true);
    expect(fixture.capturedOptions[0]?.fixtureMode).toBe(true);
  });

  it.each([false, true])("keeps native collaboration scoped across offline bootstrap and reconnect (fixtureMode=%s)", async (fixtureMode) => {
    const profileDir = makeTempDir("nex-native-offline-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const { createHash } = await import("node:crypto");
    const origin = fixtureMode ? "http://127.0.0.1:8799" : "https://core.example.com";
    const wsHash = createHash("sha256").update(JSON.stringify([origin, "core-off", "workspace", "ws-off"])).digest("hex");
    const wsDir = path.join(profileDir, "devices", wsHash);
    mkdirSync(wsDir, { recursive: true });
    writeFileSync(
      path.join(wsDir, "binding.bin"),
      safeStorage.encryptString(
        JSON.stringify({
          deviceId: "dev-off",
          token: "dt-off",
          origin,
          workspaceCoreId: "ws-off",
          sessionId: "sess-off",
          credentialId: "cred-off",
        }),
      ),
    );
    writeFileSync(path.join(wsDir, "key.bin"), safeStorage.encryptString(JSON.stringify(randomBytes(32).toString("base64"))));

    let online = false;
    const mockEnv: NodeJS.ProcessEnv = { NEX_TEST_PATH: "/mock/offline" };
    const capturedOptions: Array<Record<string, unknown> | undefined> = [];
    const tn = makeTestDeviceNode();
    let syncBridgeCalls = 0;
    let setScopeCalls = 0;
    let reclaimCalls = 0;
    let linkCalls = 0;
    (tn.node as unknown as { syncBridge: () => void }).syncBridge = () => {
      syncBridgeCalls += 1;
    };
    const bridgeSpy = tn.node.bridge as unknown as {
      setScope: () => void;
      ensureEndpointsReclaimed: () => Promise<null>;
      link: () => void;
    };
    bridgeSpy.setScope = () => {
      setScopeCalls += 1;
    };
    bridgeSpy.ensureEndpointsReclaimed = async () => {
      reclaimCalls += 1;
      return null;
    };
    bridgeSpy.link = () => {
      linkCalls += 1;
    };

    const endpoint = makeTestIpcEndpoint(profileDir, "native-off");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      fixtureMode,
      agentEnv: mockEnv,
      request: async (_origin, route) => {
        if (!online) throw new Error("fetch failed: ECONNREFUSED");
        if (route === "/api/session") {
          return { authenticated: true, sessionId: "sess-off", coreId: "core-off", expiresAt: Date.now() + 3_600_000 };
        }
        if (route === "/api/state") {
          return {
            sync: { coreId: "ws-off" },
            devices: [{ id: "dev-off", status: "bound", credential_id: "cred-off" }],
          };
        }
        return { ok: true };
      },
      createNode: (_dir, _key, _changed, _origin, options) => {
        capturedOptions.push(options as Record<string, unknown> | undefined);
        return tn;
      },
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();

    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    const session = {
      origin,
      name: "PC",
      token: "tok-off",
      coreId: "core-off",
      sessionId: "sess-off",
      expiresAt: Date.now() + 3_600_000,
    };
    await cli.call("set_session", { interactive: true, isNewLogin: true, session });
    await waitUntil(() => reclaimCalls === 1, 3_000, "offline bootstrap reclaim");

    expect(capturedOptions).toHaveLength(1);
    expect(capturedOptions[0]?.autoConnect).toBe(false);
    expect(capturedOptions[0]?.fixtureMode).toBe(fixtureMode);
    expect(capturedOptions[0]?.cliAgents).toEqual(fixtureMode ? true : { env: mockEnv, nativeNex: true });
    expect(syncBridgeCalls).toBe(1);
    expect(setScopeCalls).toBe(1);
    expect(reclaimCalls).toBe(1);
    // Offline bootstrap prepares local reclamation only; it never configures/links or publishes native endpoints while offline.
    expect(tn.configured).toHaveLength(0);
    expect(linkCalls).toBe(0);

    // Coming back online reuses the offline-bootstrapped runtime (with nativeNex: true already wired) instead of recreating it.
    online = true;
    await cli.call("set_session", { interactive: false, isNewLogin: false, session });
    await waitUntil(() => tn.configured.length === 1, 3_000, "online confirm reuse");
    expect(capturedOptions).toHaveLength(1);
    expect(tn.configured[0]).toMatchObject({ deviceId: "dev-off", origin, cliAgents: true });
  });

  it("rejects non-JSON/empty/non-object HTTP 200 responses with 502 in defaultCoreRequest and preserves HTTP error statuses", async () => {
    const origFetch = globalThis.fetch;
    try {
      globalThis.fetch = (async () =>
        new Response("<html><body>Captive Portal</body></html>", {
          status: 200,
          headers: { "Content-Type": "text/html" },
        })) as typeof fetch;
      await expect(defaultCoreRequest("https://core.example.com", "/api/session")).rejects.toMatchObject({ status: 502 });

      globalThis.fetch = (async () => new Response("", { status: 200 })) as typeof fetch;
      await expect(defaultCoreRequest("https://core.example.com", "/api/session")).rejects.toMatchObject({ status: 502 });

      globalThis.fetch = (async () =>
        new Response("[]", { status: 200, headers: { "Content-Type": "application/json" } })) as typeof fetch;
      await expect(defaultCoreRequest("https://core.example.com", "/api/session")).rejects.toMatchObject({ status: 502 });

      globalThis.fetch = (async () =>
        new Response("null", { status: 200, headers: { "Content-Type": "application/json" } })) as typeof fetch;
      await expect(defaultCoreRequest("https://core.example.com", "/api/session")).rejects.toMatchObject({ status: 502 });

      globalThis.fetch = (async () =>
        new Response(JSON.stringify({ error: "WAF blocked" }), {
          status: 403,
          headers: { "Content-Type": "application/json" },
        })) as typeof fetch;
      await expect(defaultCoreRequest("https://core.example.com", "/api/session")).rejects.toMatchObject({
        status: 403,
        message: "WAF blocked",
      });

      globalThis.fetch = (async () =>
        new Response(JSON.stringify({ authenticated: true }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        })) as typeof fetch;
      expect(await defaultCoreRequest("https://core.example.com", "/api/session")).toEqual({ authenticated: true });
    } finally {
      globalThis.fetch = origFetch;
    }
  });

  it("never deletes session.bin or triggers device_revoked on HTTP 403 or malformed 200 payloads across checkSessionAuth, binding check, and resume_active", async () => {
    const profileDir = makeTempDir("nex-403-malformed-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const secretToken = "tok-super-secret-do-not-log-12345";
    const logs: string[] = [];
    let sessionMode: "ok" | "http403" | "empty200" | "http401" = "ok";
    let bindingMode: "bound" | "http403" | "empty200" | "404_bad_state" = "bound";

    const endpoint = makeTestIpcEndpoint(profileDir, "403-malformed");
    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          if (sessionMode === "http403") throw Object.assign(new Error("Forbidden"), { status: 403 });
          if (sessionMode === "empty200") return {};
          if (sessionMode === "http401") throw Object.assign(new Error("Unauthorized"), { status: 401 });
          return { authenticated: true, sessionId: "sess-403", coreId: "core-403", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") {
          if (bindingMode === "404_bad_state") return {};
          return { sync: { coreId: "ws-403" }, devices: [{ id: "dev-403", status: "bound", credential_id: "cred-403" }] };
        }
        if (route === "/api/devices") {
          return { deviceId: "dev-403", token: "dt-403", credentialId: "cred-403" };
        }
        if (route.startsWith("/api/devices/binding")) {
          if (bindingMode === "http403") throw Object.assign(new Error("Forbidden"), { status: 403 });
          if (bindingMode === "empty200") return {};
          if (bindingMode === "404_bad_state") throw Object.assign(new Error("Not Found"), { status: 404 });
          return { deviceId: "dev-403", status: "bound", credentialId: "cred-403" };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => ({
            stopped: [],
            alreadyExited: [],
            skipped: [],
            failed: [],
            unverified: [],
            hcListStatus: "verified" as const,
            runtimesStatus: "verified" as const,
          }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      log: (_level, msg) => logs.push(msg),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();

    const cli = new DaemonIpcClient({ endpoint, platform: "linux" });
    cleanups.push(() => cli.close());
    await cli.connect();
    await cli.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: {
        origin: "https://core.example.com",
        name: "My PC",
        token: secretToken,
        coreId: "core-403",
        sessionId: "sess-403",
        expiresAt: Date.now() + 3_600_000,
      },
    });
    await waitUntil(() => daemon.publicState().deviceId === "dev-403", 3_000, "dev-403 bound");
    const sessionFile = path.join(profileDir, "daemon", "session.bin");
    expect(existsSync(sessionFile)).toBe(true);

    // 1. HTTP 403 and empty 200 `{}` during checkSessionAuth return network_error and keep session.bin intact.
    sessionMode = "http403";
    expect(await daemon.checkSessionAuth({ loginGeneration: 1, tokenVersion: 1 })).toMatchObject({ action: "network_error" });
    expect(daemon.getSessionSnapshot().state).toBe("active");
    expect(existsSync(sessionFile)).toBe(true);

    sessionMode = "empty200";
    expect(await daemon.checkSessionAuth({ loginGeneration: 1, tokenVersion: 1 })).toMatchObject({ action: "network_error" });
    expect(daemon.getSessionSnapshot().state).toBe("active");
    expect(existsSync(sessionFile)).toBe(true);

    // 2. HTTP 403, missing status in /api/devices/binding, and missing devices array in /api/state fallback all return network_offline.
    sessionMode = "ok";
    bindingMode = "http403";
    expect(await daemon.checkDeviceBinding()).toMatchObject({ status: "network_offline" });
    bindingMode = "empty200";
    expect(await daemon.checkDeviceBinding()).toMatchObject({ status: "network_offline" });
    bindingMode = "404_bad_state";
    expect(await daemon.checkDeviceBinding()).toMatchObject({ status: "network_offline" });
    expect(daemon.getSessionSnapshot().state).toBe("active");
    expect(existsSync(sessionFile)).toBe(true);

    // 3. Stop daemon cleanly (`stopped_by_user`), reopen in stopped state, and verify HTTP 403 / empty 200 on resume_active keep session.bin.
    await daemon.executeStopIntent("stopped_by_user", { reason: "test_stop", revoke: false });
    await daemon.releaseAndClose();

    const stoppedEp = makeTestIpcEndpoint(profileDir, "403-stopped");
    const stoppedDaemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: stoppedEp,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          if (sessionMode === "http403") throw Object.assign(new Error("Forbidden"), { status: 403 });
          if (sessionMode === "empty200") return {};
          if (sessionMode === "http401") throw Object.assign(new Error("Unauthorized"), { status: 401 });
          return { authenticated: true, sessionId: "sess-403", coreId: "core-403", expiresAt: Date.now() + 7_200_000 };
        }
        return { sync: { coreId: "ws-403" }, devices: [] };
      },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => ({
            stopped: [],
            alreadyExited: [],
            skipped: [],
            failed: [],
            unverified: [],
            hcListStatus: "verified" as const,
            runtimesStatus: "verified" as const,
          }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      log: (_level, msg) => logs.push(msg),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => stoppedDaemon.releaseAndClose());
    await stoppedDaemon.start();

    const stoppedSnap = stoppedDaemon.getSessionSnapshot();
    expect(stoppedSnap.state).toBe("stopped");
    expect(stoppedSnap.hasPersistedSession).toBe(true);
    expect(stoppedSnap.origin).toBe("https://core.example.com");
    expect(stoppedSnap.name).toBe("My PC");
    expect(stoppedSnap.token).toBeUndefined();

    // Stopped daemon with valid persisted session MUST NOT return invalidated on checkSessionAuth!
    const stoppedAuth = await stoppedDaemon.checkSessionAuth({ loginGeneration: 1, tokenVersion: 1 });
    expect(stoppedAuth.action).toBe("network_error");
    expect(existsSync(sessionFile)).toBe(true);

    const stoppedCli = new DaemonIpcClient({ endpoint: stoppedEp, platform: "linux" });
    cleanups.push(() => stoppedCli.close());
    await stoppedCli.connect();
    const seqStopped = stoppedDaemon.locks.readDesiredState().commandSeq;

    sessionMode = "http403";
    expect(await stoppedCli.call("resume_active", { interactive: true, expectedCommandSeq: seqStopped })).toMatchObject({
      resumed: false,
      reason: "session_verify_failed",
    });
    expect(existsSync(sessionFile)).toBe(true);

    sessionMode = "empty200";
    expect(await stoppedCli.call("resume_active", { interactive: true, expectedCommandSeq: seqStopped })).toMatchObject({
      resumed: false,
      reason: "session_verify_failed",
    });
    expect(existsSync(sessionFile)).toBe(true);

    // Startup resume helper preserves retryable state on session_verify_failed / thrown errors and recovers once Core is reachable.
    const fakeCtrl = {
      sessionSnapshot: () => stoppedDaemon.getSessionSnapshot(),
      resumeActive: async (opts?: { interactive?: boolean; autoRelaunch?: boolean; expectedCommandSeq?: number }) =>
        (await stoppedCli.call("resume_active", opts ?? {})) as Record<string, unknown>,
    };
    const retryableRes = await attemptStoppedDaemonStartupResume(fakeCtrl, { expectedCommandSeq: seqStopped });
    expect(retryableRes).toMatchObject({
      status: "retryable",
      canRetry: true,
      error: STOPPED_RESUME_NETWORK_ERROR,
      hint: { origin: "https://core.example.com", name: "My PC" },
    });

    sessionMode = "ok";
    const resumedRes = await attemptStoppedDaemonStartupResume(fakeCtrl, { expectedCommandSeq: seqStopped });
    expect(resumedRes.status).toBe("resumed");
    expect(resumedRes.session?.state).toBe("active");

    // Genuine HTTP 401 still invalidates and deletes session.bin cleanly.
    sessionMode = "http401";
    expect(await stoppedDaemon.checkSessionAuth({ loginGeneration: 1, tokenVersion: 1 })).toMatchObject({
      action: "invalidated",
    });
    expect(existsSync(sessionFile)).toBe(false);

    // Diagnostic logs must never contain raw Bearer token secrets.
    expect(logs.join("\n")).not.toContain(secretToken);
  });

  it("waits on in-flight stop_all commandSeq after IPC timeout without incrementing commandSeq or triggering a second scan", async () => {
    const profileDir = makeTempDir("nex-inflight-stop-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const endpoint = makeTestIpcEndpoint(profileDir, "inflight-stop");
    let enteredShutdown!: () => void;
    const shutdownEntered = new Promise<void>((resolve) => { enteredShutdown = resolve; });
    let releaseShutdown!: () => void;
    const shutdownGate = new Promise<void>((resolve) => { releaseShutdown = resolve; });
    let node!: ReturnType<typeof makeTestDeviceNode>;

    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          return { authenticated: true, sessionId: "sess-if", coreId: "core-if", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") return { sync: { coreId: "ws-if" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-if", token: "dt-if", credentialId: "cred-if" };
        return { ok: true };
      },
      createNode: () => {
        node = makeTestDeviceNode({
          shutdownBehavior: async () => {
            enteredShutdown();
            await shutdownGate;
            return {
              verified: true,
              activeCallsAborted: 0,
              approvalsClosedGone: 0,
              cliCleanup: { stopped: [], alreadyExited: [], skipped: [], failed: [], unverified: [], hcListStatus: "verified", runtimesStatus: "verified" },
              unverifiedCommands: [],
            };
          },
        });
        return node;
      },
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => ({
            stopped: [],
            alreadyExited: [],
            skipped: [],
            failed: [],
            unverified: [],
            hcListStatus: "verified" as const,
            runtimesStatus: "verified" as const,
          }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => {
      releaseShutdown?.();
      return daemon.releaseAndClose();
    });
    await daemon.start();

    const daemonModule = await import("./desktop-daemon.ts");
    const ctrl = new ClientDaemonController({
      daemonModule,
      profileDir,
      runtime: { runtimeDir: profileDir, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint,
    });
    cleanups.push(() => ctrl.detach());
    await ctrl.ensureConnected({ spawnIfNeeded: false });
    await ctrl.setSession(
      {
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-if",
        coreId: "core-if",
        sessionId: "sess-if",
        expiresAt: Date.now() + 3_600_000,
      },
      { interactive: true, isNewLogin: true },
    );
    await waitUntil(() => daemon.publicState().deviceId === "dev-if", 3_000, "dev-if bound");

    const seqBefore = daemon.locks.readDesiredState().commandSeq;
    const ipcClient = (ctrl as unknown as { client: DaemonIpcClient }).client;
    const origCall = ipcClient.call.bind(ipcClient);
    ipcClient.call = (async (op: string, params?: Record<string, unknown>, timeoutMs?: number) => {
      if (op === "stop_all") {
        // Forward real stop_all to Daemon, wait until cleanup is in progress on seqBefore + 1, then simulate IPC timeout.
        void origCall(op as "stop_all", params, 10_000).catch(() => {});
        await shutdownEntered;
        throw new Error("IPC call stop_all timed out");
      }
      return origCall(op as "get_state", params, timeoutMs);
    }) as typeof ipcClient.call;

    const stopPromise = ctrl.stopAllAndVerify(5_000, {
      clearSession: true,
      expectedIdentity: {
        origin: "https://core.example.com",
        coreId: "core-if",
        sessionId: "sess-if",
        loginGeneration: 1,
        tokenVersion: 1,
        expectedCommandSeq: seqBefore,
      },
    });
    await shutdownEntered;
    // Give stopAllAndVerify a moment to observe the in-flight seq and verify it did NOT increment commandSeq!
    await new Promise((resolve) => setTimeout(resolve, 120));
    expect(daemon.locks.readDesiredState().commandSeq).toBe(seqBefore + 1);

    releaseShutdown();
    const res = await stopPromise;
    expect(res.verified).toBe(true);
    expect(res.skipped).toBeFalsy();
    expect(res.commandSeq).toBe(seqBefore + 1);
    expect(daemon.locks.readDesiredState().commandSeq).toBe(seqBefore + 1);
    expect(node.stopAllCalls).toBe(1);
    expect(existsSync(path.join(profileDir, "daemon", "session.bin"))).toBe(false);

    // Also verify handleForgetLogin uses >= 60s timeout and never reports use_newer_token for non-mismatch skips.
    const observedTimeouts: number[] = [];
    const coord = createWindowsLogoutCoordinator({
      getDaemon: () =>
        ({
          readCurrentCommandSeq: () => 5,
          checkSessionAuth: async () => ({ action: "invalidated" }),
          stopAllAndVerify: async (timeoutMs?: number) => {
            if (typeof timeoutMs === "number") observedTimeouts.push(timeoutMs);
            return {
              stage: "skipped_session_mismatch",
              verified: false,
              skipped: true,
              reason: "stop_preempted",
              commandSeq: 6,
              unverifiedTargets: [],
            };
          },
        }) as unknown as ClientDaemonController,
      getSaved: () => ({ origin: "https://core.example.com", coreId: "core-if", sessionId: "sess-if", token: "tok-if" }),
      getLoginEpoch: () => 1,
      bumpLoginEpoch: () => {},
      getLastAuthoritativeSession: () => ({ loginGeneration: 1, tokenVersion: 1 }),
      applyAuthoritativeSession: async () => ({ applied: true }),
      clearCredentialsAndResetWindow: async () => {},
    });
    const forgetRes = await coord.handleForgetLogin();
    expect(observedTimeouts).toEqual([60_000]);
    expect(forgetRes).toEqual({ kept: true, reason: "stop_preempted" });
  });

  it("injects NODE_USE_ENV_PROXY=1 and rotates >2MB daemon.log to daemon.log.1 in spawnClientDaemon with safe fallback", () => {
    const profileDir = makeTempDir("nex-daemon-log-");
    const daemonDir = path.join(profileDir, "daemon");
    mkdirSync(daemonDir, { recursive: true });
    const logPath = path.join(daemonDir, "daemon.log");
    const rotatedPath = path.join(daemonDir, "daemon.log.1");

    // Seed an oversized (>2 MB) daemon.log and verify rotation on spawn.
    writeFileSync(logPath, Buffer.alloc(DAEMON_LOG_MAX_BYTES + 16, "a"));
    let capturedOpts: Record<string, unknown> | undefined;
    let unrefCalled = false;
    const prevProxyEnv = process.env.NODE_USE_ENV_PROXY;
    delete process.env.NODE_USE_ENV_PROXY;
    try {
      spawnClientDaemon({
        runtime: { nodePath: "/fake/node", daemonScript: "/fake/desktop-daemon.js" },
        profileDir,
        profileName: "default",
        spawnImpl: ((_cmd: string, _args: readonly string[], opts?: Record<string, unknown>) => {
          capturedOpts = opts;
          return {
            unref: () => { unrefCalled = true; },
          } as unknown as ChildProcess;
        }) as unknown as typeof import("node:child_process").spawn,
      });
    } finally {
      if (prevProxyEnv !== undefined) process.env.NODE_USE_ENV_PROXY = prevProxyEnv;
    }

    expect(unrefCalled).toBe(true);
    expect((capturedOpts?.env as Record<string, string>)?.NODE_USE_ENV_PROXY).toBe("1");
    expect(Array.isArray(capturedOpts?.stdio)).toBe(true);
    const stdio = capturedOpts?.stdio as unknown[];
    expect(stdio[0]).toBe("ignore");
    expect(typeof stdio[1]).toBe("number");
    expect(stdio[1]).toBe(stdio[2]);
    expect(existsSync(rotatedPath)).toBe(true);
    expect(statSync(rotatedPath).size).toBe(DAEMON_LOG_MAX_BYTES + 16);
    expect(existsSync(logPath)).toBe(true);
    expect(statSync(logPath).size).toBe(0);

    // Direct openDaemonLogFd refuses a symlinked daemon.log and falls back cleanly without throwing.
    const symlinkDir = makeTempDir("nex-daemon-log-sym-");
    mkdirSync(path.join(symlinkDir, "daemon"), { recursive: true });
    const outsideFile = path.join(symlinkDir, "outside.txt");
    writeFileSync(outsideFile, "outside");
    symlinkSync(outsideFile, path.join(symlinkDir, "daemon", "daemon.log"));
    expect(openDaemonLogFd(symlinkDir)).toBeNull();

    // Normal openDaemonLogFd returns a valid fd that can be closed cleanly.
    const fd = openDaemonLogFd(profileDir);
    expect(typeof fd).toBe("number");
    if (fd !== null) closeSync(fd);
  });

  it("adopts verified clearedSessionReceipt when stop_all completes and daemon exits before IPC reply arrives, while rejecting ordinary tray stops and mismatched receipts", async () => {
    const profileDir = makeTempDir("nex-cleared-receipt-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const endpoint = makeTestIpcEndpoint(profileDir, "cleared-receipt");
    let sessionAuthorized = true;

    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          if (!sessionAuthorized) throw Object.assign(new Error("Unauthorized"), { status: 401 });
          return { authenticated: true, sessionId: "sess-rcpt", coreId: "core-rcpt", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") return { sync: { coreId: "ws-rcpt" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-rcpt", token: "dt-rcpt", credentialId: "cred-rcpt" };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => ({
            stopped: [],
            alreadyExited: [],
            skipped: [],
            failed: [],
            unverified: [],
            hcListStatus: "verified" as const,
            runtimesStatus: "verified" as const,
          }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();

    const daemonModule = await import("./desktop-daemon.ts");
    const ctrl = new ClientDaemonController({
      daemonModule,
      profileDir,
      runtime: { runtimeDir: profileDir, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint,
    });
    cleanups.push(() => ctrl.detach());
    await ctrl.ensureConnected({ spawnIfNeeded: false });
    await ctrl.setSession(
      {
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-rcpt",
        coreId: "core-rcpt",
        sessionId: "sess-rcpt",
        expiresAt: Date.now() + 3_600_000,
      },
      { interactive: true, isNewLogin: true },
    );
    await waitUntil(() => daemon.publicState().deviceId === "dev-rcpt", 3_000, "dev-rcpt bound");

    const seqBefore = daemon.locks.readDesiredState().commandSeq;
    const ipcClient = (ctrl as unknown as { client: DaemonIpcClient }).client;
    const origCall = ipcClient.call.bind(ipcClient);
    ipcClient.call = (async (op: string, params?: Record<string, unknown>, timeoutMs?: number) => {
      if (op === "stop_all") {
        // Complete real stop_all AND wait until daemon fully exits and releases runtime.lock,
        // THEN simulate the IPC reply dropping right before reaching the GUI!
        await origCall(op as "stop_all", params, 10_000);
        await waitUntil(async () => !(await daemon.locks.inspectRuntimeLock()).active, 3_000, "daemon exited after stop_all");
        throw new Error("IPC socket closed before stop_all reply reached GUI");
      }
      return origCall(op as "get_state", params, timeoutMs);
    }) as typeof ipcClient.call;

    let clearedCredentials = 0;
    const coord = createWindowsLogoutCoordinator({
      getDaemon: () => ctrl,
      getSaved: () => ({
        origin: "https://core.example.com",
        coreId: "core-rcpt",
        sessionId: "sess-rcpt",
        token: "tok-rcpt",
      }),
      getLoginEpoch: () => 1,
      bumpLoginEpoch: () => {},
      getLastAuthoritativeSession: () => ({ loginGeneration: 1, tokenVersion: 1 }),
      applyAuthoritativeSession: async () => ({ applied: true }),
      clearCredentialsAndResetWindow: async () => {
        clearedCredentials += 1;
      },
    });

    // Core rejects the session with 401 -> handleForgetLogin verifies invalidation, runs stop_all,
    // daemon finishes cleanup + writes clearedSessionReceipt + exits, then IPC reply drops.
    sessionAuthorized = false;
    const forgetRes = await coord.handleForgetLogin();
    expect(forgetRes).toEqual({ kept: false });
    expect(clearedCredentials).toBe(1);
    expect(existsSync(path.join(profileDir, "daemon", "session.bin"))).toBe(false);

    const ledgerAfter = daemon.locks.readDesiredState();
    expect(ledgerAfter.commandSeq).toBe(seqBefore + 1);
    expect(ledgerAfter.desiredState).toBe("stopped_by_user");
    expect(ledgerAfter.cleanupOutcome).toBe("verified");
    expect(ledgerAfter.clearSessionTarget).toBeUndefined();
    expect(ledgerAfter.clearedSessionReceipt).toEqual({
      commandSeq: seqBefore + 1,
      target: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-rcpt",
        sessionId: "sess-rcpt",
        loginGeneration: 1,
        tokenVersion: 1,
      },
    });

    // Matching receipt is adopted for clearSession: true, while mismatched identity/version and ordinary tray stops (no receipt) are rejected!
    const exactId = {
      origin: "https://core.example.com",
      coreId: "core-rcpt",
      sessionId: "sess-rcpt",
      loginGeneration: 1,
      tokenVersion: 1,
    };
    expect(
      ctrl.findMatchingInFlightStopLedger({ ok: true, ledger: ledgerAfter as unknown as Record<string, unknown> }, seqBefore, {
        clearSession: true,
        expectedIdentity: exactId,
        targetState: "stopped_by_user",
        lockActive: false,
      }),
    ).not.toBeNull();
    expect(
      ctrl.findMatchingInFlightStopLedger({ ok: true, ledger: ledgerAfter as unknown as Record<string, unknown> }, seqBefore, {
        clearSession: true,
        expectedIdentity: { ...exactId, sessionId: "sess-other" },
        targetState: "stopped_by_user",
        lockActive: false,
      }),
    ).toBeNull();
    expect(
      ctrl.findMatchingInFlightStopLedger({ ok: true, ledger: ledgerAfter as unknown as Record<string, unknown> }, seqBefore, {
        clearSession: true,
        expectedIdentity: { ...exactId, tokenVersion: 2 },
        targetState: "stopped_by_user",
        lockActive: false,
      }),
    ).toBeNull();
    const { clearedSessionReceipt: _omitted, ...ordinaryTrayLedger } = ledgerAfter;
    expect(
      ctrl.findMatchingInFlightStopLedger({ ok: true, ledger: ordinaryTrayLedger as unknown as Record<string, unknown> }, seqBefore, {
        clearSession: true,
        expectedIdentity: exactId,
        targetState: "stopped_by_user",
        lockActive: false,
      }),
    ).toBeNull();
  });

  it("invalidates and deletes disk session.bin on cold-start stopped_by_user resume_active 401 and authenticated:false without prior recovery", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));

    const seedColdStoppedProfile = async (prefix: string, sessionId: string, token = "tok-cold") => {
      const profileDir = makeTempDir(prefix);
      mkdirSync(path.join(profileDir, "daemon"), { recursive: true });
      const sessionFile = path.join(profileDir, "daemon", "session.bin");
      writeFileSync(
        sessionFile,
        safeStorage.encryptString(
          JSON.stringify({
            version: 1,
            loginGeneration: 1,
            tokenVersion: 1,
            sessionId,
            coreId: "core-cold",
            origin: "https://core.example.com",
            name: "Cold PC",
            token,
            expiresAt: Date.now() + 3_600_000,
            refreshCeiling: 0,
            updatedAt: Date.now(),
          }),
        ),
      );
      const locks = new ProfileLockManager(profileDir);
      const activeRt = await locks.acquireRuntimeLock();
      await locks.recordActiveScope(activeRt, { loginGeneration: 1, tokenVersion: 1, scopeKey: null });
      activeRt.release();
      const stop = await locks.submitStopIntent({
        targetState: "stopped_by_user",
        reason: "user_stop_before_cold_start",
      });
      const rt = await locks.acquireRuntimeLock();
      await locks.recordCleanupProgress(rt, stop.ledger.commandSeq, {
        phase: "verified",
        unverifiedTargets: [],
        reason: "cleanup_verified",
      });
      rt.release();
      return { profileDir, sessionFile, commandSeq: stop.ledger.commandSeq };
    };

    // (a) Cold-start from stopped_by_user (sessionRecord === null) -> resume_active hits genuine HTTP 401 before ever recovering.
    const case401 = await seedColdStoppedProfile("nex-cold-resume-401-", "sess-cold-401");
    const ep401 = makeTestIpcEndpoint(case401.profileDir, "cold-401");
    const d401 = new NexBotDesktopDaemon({
      profileDir: case401.profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: ep401,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") throw Object.assign(new Error("Unauthorized"), { status: 401 });
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => d401.releaseAndClose());
    await d401.start();
    expect(d401.getSessionSnapshot()).toMatchObject({ state: "stopped", hasPersistedSession: true });

    const cli401 = new DaemonIpcClient({ endpoint: ep401, platform: "linux" });
    cleanups.push(() => cli401.close());
    await cli401.connect();
    expect(
      await cli401.call("resume_active", { interactive: true, expectedCommandSeq: case401.commandSeq }),
    ).toMatchObject({ resumed: false, reason: "session_invalidated" });
    expect(existsSync(case401.sessionFile)).toBe(false);
    expect(d401.getSessionSnapshot()).toMatchObject({ state: "invalidated", hasPersistedSession: false });
    expect(await d401.checkSessionAuth({ loginGeneration: 1, tokenVersion: 1 })).toMatchObject({
      action: "invalidated",
    });

    // (b) Cold-start from stopped_by_user -> resume_active receives HTTP 200 { authenticated: false }.
    const caseFalse = await seedColdStoppedProfile("nex-cold-resume-false-", "sess-cold-false");
    const epFalse = makeTestIpcEndpoint(caseFalse.profileDir, "cold-false");
    const dFalse = new NexBotDesktopDaemon({
      profileDir: caseFalse.profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: epFalse,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") return { authenticated: false };
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => dFalse.releaseAndClose());
    await dFalse.start();
    expect(dFalse.getSessionSnapshot()).toMatchObject({ state: "stopped", hasPersistedSession: true });

    const cliFalse = new DaemonIpcClient({ endpoint: epFalse, platform: "linux" });
    cleanups.push(() => cliFalse.close());
    await cliFalse.connect();
    expect(
      await cliFalse.call("resume_active", { interactive: true, expectedCommandSeq: caseFalse.commandSeq }),
    ).toMatchObject({ resumed: false, reason: "session_invalidated" });
    expect(existsSync(caseFalse.sessionFile)).toBe(false);
    expect(dFalse.getSessionSnapshot()).toMatchObject({ state: "invalidated", hasPersistedSession: false });
    expect(await dFalse.checkSessionAuth({ loginGeneration: 1, tokenVersion: 1 })).toMatchObject({
      action: "invalidated",
    });

    // (c) Concurrent newer session B written to disk while cold-start resume_active 401 is in flight MUST NOT be deleted or invalidated!
    const caseNewer = await seedColdStoppedProfile("nex-cold-resume-newer-", "sess-cold-old");
    const epNewer = makeTestIpcEndpoint(caseNewer.profileDir, "cold-newer");
    const dNewer = new NexBotDesktopDaemon({
      profileDir: caseNewer.profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: epNewer,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          // Simulate a newer login B replacing session.bin before old candidate's 401 returns.
          writeFileSync(
            caseNewer.sessionFile,
            safeStorage.encryptString(
              JSON.stringify({
                version: 1,
                loginGeneration: 2,
                tokenVersion: 1,
                sessionId: "sess-cold-new-b",
                coreId: "core-cold",
                origin: "https://core.example.com",
                name: "Cold PC",
                token: "tok-cold-new-b",
                expiresAt: Date.now() + 3_600_000,
                refreshCeiling: 0,
                updatedAt: Date.now(),
              }),
            ),
          );
          throw Object.assign(new Error("Unauthorized"), { status: 401 });
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => dNewer.releaseAndClose());
    await dNewer.start();
    const cliNewer = new DaemonIpcClient({ endpoint: epNewer, platform: "linux" });
    cleanups.push(() => cliNewer.close());
    await cliNewer.connect();
    await cliNewer.call("resume_active", { interactive: true, expectedCommandSeq: caseNewer.commandSeq });
    expect(existsSync(caseNewer.sessionFile)).toBe(true);
    const preserved = JSON.parse(safeStorage.decryptString(readFileSync(caseNewer.sessionFile))) as { sessionId?: string };
    expect(preserved.sessionId).toBe("sess-cold-new-b");
    expect(dNewer.getSessionSnapshot().state).toBe("stopped");
  });

  it("treats unknown or missing device status in /api/state and legacy /api/devices/binding as transient network error without logging raw remote strings, while keeping missing-device not_found revocation", async () => {
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const { createHash } = await import("node:crypto");

    // Part 1: performBindingCheck 404 fallback -> /api/state unknown/missing status stays network_offline;
    // valid devices array explicitly missing device id still triggers not_found revocation.
    const p1Dir = makeTempDir("nex-bind-enum-check-");
    const p1Logs: string[] = [];
    let stateDevices: Array<Record<string, unknown>> = [
      { id: "dev-enum-1", status: "bound", credential_id: "cred-enum-1" },
    ];
    let bindingReturns404 = false;
    const ep1 = makeTestIpcEndpoint(p1Dir, "bind-enum-1");
    const d1 = new NexBotDesktopDaemon({
      profileDir: p1Dir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: ep1,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          return { authenticated: true, sessionId: "sess-enum-1", coreId: "core-enum-1", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") {
          return { sync: { coreId: "ws-enum-1" }, devices: stateDevices };
        }
        if (route === "/api/devices") {
          return { deviceId: "dev-enum-1", token: "dt-enum-1", credentialId: "cred-enum-1" };
        }
        if (route.startsWith("/api/devices/binding")) {
          if (bindingReturns404) throw Object.assign(new Error("Not Found"), { status: 404 });
          return { deviceId: "dev-enum-1", status: "bound", credentialId: "cred-enum-1" };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => ({
            stopped: [],
            alreadyExited: [],
            skipped: [],
            failed: [],
            unverified: [],
            hcListStatus: "verified" as const,
            runtimesStatus: "verified" as const,
          }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      log: (_level, msg) => p1Logs.push(msg),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => d1.releaseAndClose());
    await d1.start();
    const cli1 = new DaemonIpcClient({ endpoint: ep1, platform: "linux" });
    cleanups.push(() => cli1.close());
    await cli1.connect();
    await cli1.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: {
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-enum-1",
        coreId: "core-enum-1",
        sessionId: "sess-enum-1",
        expiresAt: Date.now() + 3_600_000,
      },
    });
    await waitUntil(() => d1.publicState().deviceId === "dev-enum-1", 3_000, "dev-enum-1 bound");

    bindingReturns404 = true;
    const rawUntrustedStatus = "weird_gateway_status_blob_xyz";
    stateDevices = [{ id: "dev-enum-1", status: rawUntrustedStatus, credential_id: "cred-enum-1" }];
    expect(await d1.checkDeviceBinding()).toMatchObject({ status: "network_offline", detail: "invalid_state_response" });
    expect(d1.getSessionSnapshot().state).toBe("active");
    expect(p1Logs.join("\n")).toContain("invalid_state_device_status");
    expect(p1Logs.join("\n")).not.toContain(rawUntrustedStatus);

    stateDevices = [{ id: "dev-enum-1", credential_id: "cred-enum-1" }];
    expect(await d1.checkDeviceBinding()).toMatchObject({ status: "network_offline", detail: "invalid_state_response" });
    expect(d1.getSessionSnapshot().state).toBe("active");

    // Valid devices array explicitly missing dev-enum-1 preserves genuine not_found revocation with fixed reason code.
    stateDevices = [];
    expect(await d1.checkDeviceBinding()).toMatchObject({
      status: "device_revoked",
      deviceId: "dev-enum-1",
      detail: "not_found",
    });
    expect(p1Logs.join("\n")).toContain("binding_check outcome=device_revoked reason=not_found");

    // Part 2: connectDeviceIfActive on /api/state unknown device status does NOT trigger device_revoked.
    const p2Dir = makeTempDir("nex-connect-enum-state-");
    const p2Logs: string[] = [];
    const ws2Hash = createHash("sha256")
      .update(JSON.stringify(["https://core.example.com", "core-c2", "workspace", "ws-c2"]))
      .digest("hex");
    const ws2Dir = path.join(p2Dir, "devices", ws2Hash);
    mkdirSync(ws2Dir, { recursive: true });
    writeFileSync(
      path.join(ws2Dir, "binding.bin"),
      safeStorage.encryptString(
        JSON.stringify({
          deviceId: "dev-c2",
          token: "dt-c2",
          origin: "https://core.example.com",
          workspaceCoreId: "ws-c2",
          sessionId: "sess-c2",
          credentialId: "cred-c2",
        }),
      ),
    );
    writeFileSync(path.join(ws2Dir, "key.bin"), safeStorage.encryptString(JSON.stringify(randomBytes(32).toString("base64"))));
    const rawConnectStatus = "unexpected_connect_status_abc";
    const ep2 = makeTestIpcEndpoint(p2Dir, "connect-enum-2");
    const d2 = new NexBotDesktopDaemon({
      profileDir: p2Dir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: ep2,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          return { authenticated: true, sessionId: "sess-c2", coreId: "core-c2", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") {
          return { sync: { coreId: "ws-c2" }, devices: [{ id: "dev-c2", status: rawConnectStatus, credential_id: "cred-c2" }] };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      log: (_level, msg) => p2Logs.push(msg),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => d2.releaseAndClose());
    await d2.start();
    const cli2 = new DaemonIpcClient({ endpoint: ep2, platform: "linux" });
    cleanups.push(() => cli2.close());
    await cli2.connect();
    await cli2.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: {
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-c2",
        coreId: "core-c2",
        sessionId: "sess-c2",
        expiresAt: Date.now() + 3_600_000,
      },
    });
    await waitUntil(() => p2Logs.some((line) => line.includes("invalid_state_device_status")), 3_000, "connect state invalid status logged");
    expect(d2.locks.readDesiredState().desiredState).toBe("active");
    expect(d2.canAcceptNewWork()).toBe(true);
    expect(p2Logs.join("\n")).not.toContain(rawConnectStatus);

    // Part 3: connectDeviceIfActive on legacy POST /api/devices/binding returning unknown status stays retryable (NOT revoked).
    const p3Dir = makeTempDir("nex-connect-enum-legacy-");
    const p3Logs: string[] = [];
    const ws3Hash = createHash("sha256")
      .update(JSON.stringify(["https://core.example.com", "core-c3", "workspace", "ws-c3"]))
      .digest("hex");
    const ws3Dir = path.join(p3Dir, "devices", ws3Hash);
    mkdirSync(ws3Dir, { recursive: true });
    writeFileSync(
      path.join(ws3Dir, "binding.bin"),
      safeStorage.encryptString(
        JSON.stringify({
          deviceId: "dev-c3",
          token: "dt-c3",
          origin: "https://core.example.com",
          workspaceCoreId: "ws-c3",
          sessionId: "sess-c3",
        }),
      ),
    );
    writeFileSync(path.join(ws3Dir, "key.bin"), safeStorage.encryptString(JSON.stringify(randomBytes(32).toString("base64"))));
    const rawLegacyStatus = "garbled_legacy_status_999";
    const ep3 = makeTestIpcEndpoint(p3Dir, "connect-enum-3");
    const d3 = new NexBotDesktopDaemon({
      profileDir: p3Dir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: ep3,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          return { authenticated: true, sessionId: "sess-c3", coreId: "core-c3", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") {
          return { sync: { coreId: "ws-c3" }, devices: [{ id: "dev-c3", status: "bound" }] };
        }
        if (route === "/api/devices/binding") {
          return { status: rawLegacyStatus };
        }
        return { ok: true };
      },
      createNode: () => makeTestDeviceNode(),
      log: (_level, msg) => p3Logs.push(msg),
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => d3.releaseAndClose());
    await d3.start();
    const cli3 = new DaemonIpcClient({ endpoint: ep3, platform: "linux" });
    cleanups.push(() => cli3.close());
    await cli3.connect();
    await cli3.call("set_session", {
      interactive: true,
      isNewLogin: true,
      session: {
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-c3",
        coreId: "core-c3",
        sessionId: "sess-c3",
        expiresAt: Date.now() + 3_600_000,
      },
    });
    await waitUntil(() => p3Logs.some((line) => line.includes("invalid_legacy_binding_status")), 3_000, "legacy invalid status logged");
    expect(d3.locks.readDesiredState().desiredState).toBe("active");
    expect(d3.canAcceptNewWork()).toBe(true);
    expect(d3.publicState().deviceStatus).toBe("网络暂不可用，等待重连核验设备绑定");
    expect(p3Logs.join("\n")).not.toContain(rawLegacyStatus);
  });

  it("lets handleForgetLogin exit dead workspace when session credential is cleared even if a terminal remains unverified, while preserving partial_unknown ledger and rejecting session_clear failure or receipt mismatch", async () => {
    const profileDir = makeTempDir("nex-partial-forget-");
    const safeStorage = createAesKeySafeStorage(randomBytes(32));
    const endpoint = makeTestIpcEndpoint(profileDir, "partial-forget");
    let sessionAuthorized = true;

    const daemon = new NexBotDesktopDaemon({
      profileDir,
      safeStorage,
      platform: "linux",
      ipcEndpoint: endpoint,
      ipcPolicy: { platform: "linux", expectedUid: 1000, fixtureMode: true, allowedFixturePids: [process.pid] },
      inspectSocketPeer: () => ({ pid: process.pid, uid: 1000 }),
      request: async (_origin, route) => {
        if (route === "/api/session") {
          if (!sessionAuthorized) throw Object.assign(new Error("Unauthorized"), { status: 401 });
          return { authenticated: true, sessionId: "sess-pf", coreId: "core-pf", expiresAt: Date.now() + 7_200_000 };
        }
        if (route === "/api/state") return { sync: { coreId: "ws-pf" }, devices: [] };
        if (route === "/api/devices") return { deviceId: "dev-pf", token: "dt-pf", credentialId: "cred-pf" };
        return { ok: true };
      },
      createNode: () =>
        makeTestDeviceNode({
          shutdownBehavior: async () => ({
            verified: false,
            activeCallsAborted: 0,
            approvalsClosedGone: 0,
            cliCleanup: {
              stopped: [],
              alreadyExited: [],
              skipped: [],
              failed: [],
              unverified: [{ launchId: "launch-stuck-1", address: "t-stuck-1", detail: "process still alive" }],
              hcListStatus: "verified",
              runtimesStatus: "verified",
            },
            unverifiedCommands: [],
          }),
        }),
      createCleanupBridge: () =>
        ({
          setScope: () => {},
          stopAllOwned: async () => ({
            stopped: [],
            alreadyExited: [],
            skipped: [],
            failed: [],
            unverified: [{ launchId: "launch-stuck-1", address: "t-stuck-1", detail: "process still alive" }],
            hcListStatus: "verified" as const,
            runtimesStatus: "verified" as const,
          }),
          detach: async () => {},
          waitForClosed: async () => true,
        }) as unknown as CliAgentBridge,
      tickIntervalMs: 60_000,
    });
    cleanups.push(() => daemon.releaseAndClose());
    await daemon.start();

    const daemonModule = await import("./desktop-daemon.ts");
    const ctrl = new ClientDaemonController({
      daemonModule,
      profileDir,
      runtime: { runtimeDir: profileDir, nodePath: process.execPath, daemonScript: "" },
      fixtureMode: true,
      platform: "linux",
      endpoint,
    });
    cleanups.push(() => ctrl.detach());
    await ctrl.ensureConnected({ spawnIfNeeded: false });
    await ctrl.setSession(
      {
        origin: "https://core.example.com",
        name: "PC",
        token: "tok-pf",
        coreId: "core-pf",
        sessionId: "sess-pf",
        expiresAt: Date.now() + 3_600_000,
      },
      { interactive: true, isNewLogin: true },
    );
    await waitUntil(() => daemon.publicState().deviceId === "dev-pf", 3_000, "dev-pf bound");
    const seqBefore = daemon.locks.readDesiredState().commandSeq;

    let clearedCredentials = 0;
    const coord = createWindowsLogoutCoordinator({
      getDaemon: () => ctrl,
      getSaved: () => ({
        origin: "https://core.example.com",
        coreId: "core-pf",
        sessionId: "sess-pf",
        token: "tok-pf",
      }),
      getLoginEpoch: () => 1,
      bumpLoginEpoch: () => {},
      getLastAuthoritativeSession: () => ({ loginGeneration: 1, tokenVersion: 1 }),
      applyAuthoritativeSession: async () => ({ applied: true }),
      clearCredentialsAndResetWindow: async () => {
        clearedCredentials += 1;
      },
    });

    // Core confirms genuine 401 -> Daemon clears session.bin & broadcasts logged_out, but one terminal stays unverified.
    // GUI MUST exit dead workspace (kept: false) while desired-state.json remains partial_unknown (NOT verified!) for retry.
    sessionAuthorized = false;
    const forgetRes = await coord.handleForgetLogin();
    expect(forgetRes).toEqual({ kept: false, reason: "session_cleared_cleanup_unverified" });
    expect(clearedCredentials).toBe(1);
    expect(existsSync(path.join(profileDir, "daemon", "session.bin"))).toBe(false);

    const ledgerAfter = daemon.locks.readDesiredState();
    expect(ledgerAfter.commandSeq).toBe(seqBefore + 1);
    expect(ledgerAfter.desiredState).toBe("stopping");
    expect(ledgerAfter.cleanupOutcome).toBe("partial_unknown");
    expect(ledgerAfter.cleanupCompletedSeq).toBeLessThan(ledgerAfter.commandSeq);
    expect(needsCleanupOnly(ledgerAfter)).toBe(true);
    expect(ledgerAfter.unverifiedTargets.some((item) => item.kind === "session_clear")).toBe(false);
    expect(ledgerAfter.unverifiedTargets.length).toBeGreaterThan(0);
    expect(ledgerAfter.clearSessionTarget).toBeUndefined();
    expect(ledgerAfter.clearedSessionReceipt).toEqual({
      commandSeq: seqBefore + 1,
      target: {
        mode: "matching",
        origin: "https://core.example.com",
        coreId: "core-pf",
        sessionId: "sess-pf",
        loginGeneration: 1,
        tokenVersion: 1,
      },
    });

    // Negative cases: if session_clear itself remained unverified OR receipt identity/version mismatches, handleForgetLogin keeps kept: true!
    let negCleared = 0;
    const makeCoordWithStop = (stopResult: Record<string, unknown>) =>
      createWindowsLogoutCoordinator({
        getDaemon: () =>
          ({
            readCurrentCommandSeq: () => 5,
            checkSessionAuth: async () => ({ action: "invalidated" }),
            stopAllAndVerify: async () => stopResult,
          }) as unknown as ClientDaemonController,
        getSaved: () => ({
          origin: "https://core.example.com",
          coreId: "core-pf",
          sessionId: "sess-pf",
          token: "tok-pf",
        }),
        getLoginEpoch: () => 1,
        bumpLoginEpoch: () => {},
        getLastAuthoritativeSession: () => ({ loginGeneration: 1, tokenVersion: 1 }),
        applyAuthoritativeSession: async () => ({ applied: true }),
        clearCredentialsAndResetWindow: async () => {
          negCleared += 1;
        },
      });

    const sessionClearFailed = await makeCoordWithStop({
      stage: "cleanup_partial_unknown",
      verified: false,
      commandSeq: 6,
      unverifiedTargets: [{ kind: "session_clear", id: "session.bin", reason: "EACCES" }],
      ledger: {
        commandSeq: 6,
        cleanupOutcome: "partial_unknown",
        clearedSessionReceipt: {
          commandSeq: 6,
          target: {
            mode: "matching",
            origin: "https://core.example.com",
            coreId: "core-pf",
            sessionId: "sess-pf",
            loginGeneration: 1,
            tokenVersion: 1,
          },
        },
      },
      session: { state: "logged_out", loginGeneration: 1, tokenVersion: 1 },
    }).handleForgetLogin();
    expect(sessionClearFailed).toEqual({ kept: true, reason: "stop_unverified" });

    const receiptMismatched = await makeCoordWithStop({
      stage: "cleanup_partial_unknown",
      verified: false,
      commandSeq: 6,
      unverifiedTargets: [{ kind: "herdr_terminal", id: "t-stuck-1", reason: "alive" }],
      ledger: {
        commandSeq: 6,
        cleanupOutcome: "partial_unknown",
        clearedSessionReceipt: {
          commandSeq: 6,
          target: {
            mode: "matching",
            origin: "https://core.example.com",
            coreId: "core-pf",
            sessionId: "sess-other",
            loginGeneration: 1,
            tokenVersion: 1,
          },
        },
      },
      session: { state: "logged_out", loginGeneration: 1, tokenVersion: 1 },
    }).handleForgetLogin();
    expect(receiptMismatched).toEqual({ kept: true, reason: "stop_unverified" });
    expect(negCleared).toBe(0);
  });
});
