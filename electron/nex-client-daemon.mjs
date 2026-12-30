// Electron GUI controller for attaching to, spawning, detaching from, and stopping
// the standalone `NexBot Desktop Daemon` (v4 plan Stage 2: §3.3, §3.4, §3.7, §4.1).
//
// Key invariants:
// - GUI exit/crash only detaches the IPC link; it NEVER terminates the Daemon or Agent tasks.
// - Subscribe-before-snapshot monotonic `(loginGeneration, tokenVersion)` ordering prevents
//   missing a token rotation or overwriting a newer event with a stale snapshot (R05).
// - When IPC is unreachable while Daemon holds `runtime.lock`, `stopAllAndVerify()` submits
//   a stop intent under short-held `control.lock` and NEVER reports success until the
//   `runtime.lock` holder verifies cleanup (`cleanupCompletedSeq >= commandSeq`) (F01).
// - Trusted main-bundle `runtime-manifest-verify.mjs` verifies `$INSTDIR/resources/client-executor/runtime-manifest.json`
//   BEFORE dynamically importing `desktop-daemon.js` and stages outside `$INSTDIR` (S2.25 / R02 / R11).
// - Install-scope profile registry tracks ALL profiles sharing one install directory so updates
//   and headless `--uninstall-stop` inspect every profile under this installation (S2.23 / S2.24).
import { execFileSync, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { closeSync, existsSync, linkSync, lstatSync, mkdirSync, openSync, readdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  RUNTIME_MANIFEST_FILENAME,
  loadTrustedRuntimeAnchor,
  requiredRuntimeFilesForPlatform,
  stageRuntimeAtomicallyTrusted,
  verifyRuntimeDirectoryTrusted,
} from "./runtime-manifest-verify.mjs";

/**
 * Gates the Windows floating window behind a verified `/api/auth/status` check for the exact
 * active window `(origin, coreId, sessionId)`:
 * - Never sends a Bearer token to an origin that does not match `saved.origin`.
 * - Never falls back to `saved.token` when the authoritative Daemon snapshot belongs to a
 *   different origin/coreId/sessionId or is not `active`.
 * - Re-verifies origin, coreId, sessionId, loginEpoch, and Daemon snapshot after the response.
 */
export function createWorkspaceFloatReadinessGate({
  isQuitting = () => false,
  getLoginEpoch,
  getOrigin,
  getSaved,
  getDaemon = () => undefined,
  requestAuthStatus,
  onReset,
  onReady,
}) {
  let floatIdentity;
  let inFlight;

  const matchesDaemonSnapshot = (snap, expected) =>
    Boolean(
      snap &&
      snap.state === "active" &&
      snap.origin === expected.origin &&
      snap.coreId === expected.coreId &&
      snap.sessionId === expected.sessionId,
    );

  function reset() {
    floatIdentity = undefined;
    inFlight = undefined;
    onReset?.();
  }

  function floatOrigin() {
    const currentOrigin = getOrigin?.();
    const currentSaved = getSaved?.();
    if (
      isQuitting() ||
      !floatIdentity ||
      !currentOrigin ||
      !currentSaved ||
      floatIdentity.epoch !== getLoginEpoch() ||
      floatIdentity.origin !== currentOrigin ||
      currentSaved.origin !== currentOrigin ||
      currentSaved.coreId !== floatIdentity.coreId ||
      currentSaved.sessionId !== floatIdentity.sessionId
    ) {
      return undefined;
    }
    const daemon = getDaemon?.();
    if (daemon && !matchesDaemonSnapshot(daemon.sessionSnapshot?.(), floatIdentity)) {
      return undefined;
    }
    return currentOrigin;
  }

  async function ensureReady() {
    const currentOrigin = getOrigin?.();
    const currentSaved = getSaved?.();
    if (
      isQuitting() ||
      !currentOrigin ||
      !currentSaved ||
      currentSaved.origin !== currentOrigin ||
      !currentSaved.coreId ||
      !currentSaved.sessionId
    ) {
      return false;
    }
    const epoch = getLoginEpoch();
    const expected = {
      epoch,
      origin: currentOrigin,
      coreId: currentSaved.coreId,
      sessionId: currentSaved.sessionId,
    };
    const daemonBefore = getDaemon?.();
    const snapBefore = daemonBefore?.sessionSnapshot?.();
    if (daemonBefore && !matchesDaemonSnapshot(snapBefore, expected)) {
      return false;
    }
    if (
      floatIdentity &&
      floatIdentity.epoch === expected.epoch &&
      floatIdentity.origin === expected.origin &&
      floatIdentity.coreId === expected.coreId &&
      floatIdentity.sessionId === expected.sessionId
    ) {
      return true;
    }
    if (
      inFlight &&
      inFlight.epoch === expected.epoch &&
      inFlight.origin === expected.origin &&
      inFlight.coreId === expected.coreId &&
      inFlight.sessionId === expected.sessionId
    ) {
      return inFlight.promise;
    }
    const token = daemonBefore ? (snapBefore?.token || currentSaved.token) : currentSaved.token;
    if (!token) return false;
    const run = (async () => {
      let authStatus;
      try {
        authStatus = await requestAuthStatus(expected.origin, token);
      } catch {
        return false;
      }
      const latestOrigin = getOrigin?.();
      const latestSaved = getSaved?.();
      const daemonAfter = getDaemon?.();
      if (
        isQuitting() ||
        epoch !== getLoginEpoch() ||
        !latestOrigin ||
        !latestSaved ||
        latestOrigin !== expected.origin ||
        latestSaved.origin !== expected.origin ||
        latestSaved.coreId !== expected.coreId ||
        latestSaved.sessionId !== expected.sessionId ||
        (daemonAfter && !matchesDaemonSnapshot(daemonAfter.sessionSnapshot?.(), expected))
      ) {
        return false;
      }
      const ready =
        authStatus?.authenticated === true &&
        authStatus?.account?.needsNickname !== true &&
        authStatus?.coreId === expected.coreId &&
        authStatus?.sessionId === expected.sessionId;
      if (ready) {
        floatIdentity = expected;
        onReady?.();
        return true;
      }
      reset();
      return false;
    })();
    const entry = { ...expected, promise: run };
    inFlight = entry;
    try {
      return await run;
    } finally {
      if (inFlight === entry) inFlight = undefined;
    }
  }

  return {
    floatOrigin,
    reset,
    ensureReady,
  };
}

/**
 * Tracks a post-registration pending resume so manual "重新连接" retries stay pinned to the
 * exact registered `(origin, coreId, sessionId)` and cancel cleanly if Daemon switches sessions.
 */
export function createRegistrationResumeGuard({
  getSaved,
  getDaemon = () => undefined,
  createId = () => randomBytes(16).toString("hex"),
} = {}) {
  let pending;

  const matchesState = (target) => {
    if (!target) return false;
    const currentSaved = getSaved?.();
    if (
      !currentSaved ||
      currentSaved.origin !== target.origin ||
      currentSaved.coreId !== target.coreId ||
      currentSaved.sessionId !== target.sessionId
    ) {
      return false;
    }
    const daemon = getDaemon?.();
    if (daemon) {
      const snap = daemon.sessionSnapshot?.();
      const sameActive =
        snap?.state === "active" &&
        snap.origin === target.origin &&
        snap.coreId === target.coreId &&
        snap.sessionId === target.sessionId;
      if (!sameActive) return false;
    }
    return true;
  };

  return {
    get() {
      return pending ? { ...pending } : undefined;
    },
    clear() {
      const had = Boolean(pending);
      pending = undefined;
      return had;
    },
    arm(identity) {
      if (!identity?.origin || !identity?.coreId || !identity?.sessionId || !matchesState(identity)) {
        pending = undefined;
        return undefined;
      }
      pending = {
        id: createId(),
        origin: identity.origin,
        coreId: identity.coreId,
        sessionId: identity.sessionId,
      };
      return { ...pending };
    },
    isSuperseded(target = pending) {
      if (!target) return false;
      return !matchesState(target);
    },
    clearIfDifferent(identity) {
      if (!pending) return false;
      if (
        !identity ||
        identity.origin !== pending.origin ||
        identity.coreId !== pending.coreId ||
        identity.sessionId !== pending.sessionId
      ) {
        pending = undefined;
        return true;
      }
      return false;
    },
    resolveManualResume(requestedResumeId) {
      const reqId = typeof requestedResumeId === "string" && requestedResumeId ? requestedResumeId : undefined;
      if (!reqId && !pending) return { mode: "normal" };
      if (!pending || (reqId && pending.id !== reqId) || !matchesState(pending)) {
        pending = undefined;
        return { mode: "cancelled" };
      }
      return {
        mode: "registration",
        expected: { ...pending },
      };
    },
  };
}

/** Compares two `(loginGeneration, tokenVersion)` pairs monotonically. */
export function isSessionVersionNewerOrEqual(next, current) {
  if (!next || typeof next.loginGeneration !== "number" || typeof next.tokenVersion !== "number") return false;
  if (!current || typeof current.loginGeneration !== "number" || typeof current.tokenVersion !== "number") return true;
  if (next.loginGeneration !== current.loginGeneration) return next.loginGeneration > current.loginGeneration;
  return next.tokenVersion >= current.tokenVersion;
}

/**
 * Single serialized Cookie & authoritative session applier shared by Electron main & tests (S2.34):
 * - Re-verifies monotonic `(loginGeneration, tokenVersion)` INSIDE the serialized queue right before
 *   writing Chromium cookies or committing `saved`, so a late V1 reply NEVER overwrites V2.
 * - NEVER accepts a caller-supplied `targetOrigin` overriding `snap.origin`; strictly verifies
 *   `expectedIdentity` `(origin, coreId, sessionId)` when supplied so Account B's token can NEVER
 *   be written into Account A's Cookie jar across different origins/Cores/sessions!
 */
export function createAuthoritativeSessionApplier({
  fixtureMode = false,
  isOriginAllowed = () => true,
  shouldWriteCookie = () => true,
  setSessionCookie,
  onCommit,
  onBroadcast,
  initialVersion = { loginGeneration: 0, tokenVersion: 0 },
} = {}) {
  let queue = Promise.resolve();
  let lastVersion = {
    loginGeneration: Number(initialVersion?.loginGeneration ?? 0),
    tokenVersion: Number(initialVersion?.tokenVersion ?? 0),
  };
  let lastState = "logged_out";

  const isOlder = (next, current) => {
    const ng = Number(next?.loginGeneration ?? 0);
    const nv = Number(next?.tokenVersion ?? 0);
    const cg = Number(current?.loginGeneration ?? 0);
    const cv = Number(current?.tokenVersion ?? 0);
    return ng < cg || (ng === cg && nv < cv);
  };

  return {
    getLastVersion() {
      return { ...lastVersion };
    },
    getLastState() {
      return lastState;
    },
    setLastVersion(ver, state) {
      if (!ver || typeof ver !== "object") return;
      if (!isOlder(ver, lastVersion)) {
        lastVersion = {
          loginGeneration: Number(ver.loginGeneration ?? lastVersion.loginGeneration),
          tokenVersion: Number(ver.tokenVersion ?? lastVersion.tokenVersion),
        };
        if (typeof state === "string" && state) {
          lastState = state;
        }
      }
    },
    apply(snap, { broadcast = false, expectedIdentity } = {}) {
      const op = queue.then(async () => {
        if (!snap || typeof snap !== "object") return { applied: false, reason: "empty" };
        if (isOlder(snap, lastVersion)) {
          return { applied: false, reason: "stale" };
        }
        const sameVersion =
          Number(snap.loginGeneration ?? 0) === lastVersion.loginGeneration &&
          Number(snap.tokenVersion ?? 0) === lastVersion.tokenVersion;
        // Reject late equal-version `active` events AFTER verified `logged_out`/`invalidated` at the same version (R6.02)!
        if (
          sameVersion &&
          snap.state === "active" &&
          (lastState === "logged_out" || lastState === "invalidated")
        ) {
          return { applied: false, reason: "stale" };
        }
        if (expectedIdentity) {
          if (
            snap.state !== "active" ||
            !snap.origin ||
            (expectedIdentity.origin && snap.origin !== expectedIdentity.origin) ||
            (expectedIdentity.coreId && snap.coreId !== expectedIdentity.coreId) ||
            (expectedIdentity.sessionId && snap.sessionId !== expectedIdentity.sessionId)
          ) {
            return { applied: false, reason: "identity_mismatch" };
          }
        }
        const nextOrigin = typeof snap.origin === "string" && snap.origin ? snap.origin : "";
        if (snap.state === "active" && snap.token && nextOrigin && (!fixtureMode || isOriginAllowed(nextOrigin))) {
          if (shouldWriteCookie(nextOrigin, expectedIdentity)) {
            await setSessionCookie?.(nextOrigin, snap.token, snap);
          }
          onCommit?.(snap, nextOrigin);
        }
        lastVersion = {
          loginGeneration: Number(snap.loginGeneration ?? lastVersion.loginGeneration),
          tokenVersion: Number(snap.tokenVersion ?? lastVersion.tokenVersion),
        };
        if (typeof snap.state === "string" && snap.state) {
          lastState = snap.state;
        }
        if (broadcast) {
          onBroadcast?.({
            loginGeneration: lastVersion.loginGeneration,
            tokenVersion: lastVersion.tokenVersion,
            state: snap.state,
          });
        }
        return { applied: true, session: { ...lastVersion }, state: lastState };
      });
      queue = op.then(() => {}, () => {});
      return op;
    },
  };
}

/**
 * Shared Windows main-process logout / forget-login / disconnect coordinator used directly by
 * `electron/nex-client-main.mjs` and tests (S2.19 / R6.02):
 * - `handleDeviceStop()` returns `{ skipped: true }` on account/session mismatch so renderer aborts
 *   immediately (ZERO Core `/api/auth/logout`, ZERO cache purge, ZERO `forgetLogin`).
 * - On verified explicit logout, records `verifiedLogoutContext` bound to `(epoch, origin, coreId, sessionId,
 *   loginGeneration, tokenVersion)` so `handleForgetLogin()` completes cleanly back to the login page WITHOUT
 *   looping through a dead session, while STILL preserving Account B if B took over concurrently!
 * - `handleDisconnect()` re-verifies `disconnectEpoch === getLoginEpoch()` and identity BOTH before AND after
 *   awaiting `/api/auth/logout` right before `clearStorageData()` so a concurrent login B is NEVER wiped!
 */
function matchesClearSessionTargetStrict(target, expectedIdentity) {
  if (!target || typeof target !== "object") return false;
  if (!expectedIdentity) return target.mode === "all";
  if (target.mode !== "matching") return false;
  const expectedOrigin = expectedIdentity.origin || undefined;
  const expectedCoreId = expectedIdentity.coreId || undefined;
  const expectedSessionId = expectedIdentity.sessionId || undefined;
  const expectedGen =
    typeof expectedIdentity.loginGeneration === "number" ? expectedIdentity.loginGeneration : undefined;
  const expectedVer =
    typeof expectedIdentity.tokenVersion === "number" ? expectedIdentity.tokenVersion : undefined;
  if ((target.origin || undefined) !== expectedOrigin) return false;
  if ((target.coreId || undefined) !== expectedCoreId) return false;
  if ((target.sessionId || undefined) !== expectedSessionId) return false;
  if (target.loginGeneration !== expectedGen) return false;
  if (target.tokenVersion !== expectedVer) return false;
  return true;
}

export function createWindowsLogoutCoordinator({
  getDaemon,
  getLegacyDevice = () => undefined,
  getSaved,
  getLoginEpoch,
  bumpLoginEpoch,
  getLastAuthoritativeSession,
  applyAuthoritativeSession,
  closeFloating,
  resetFloat,
  requestCoreLogout,
  clearCredentialsAndResetWindow,
}) {
  let verifiedLogoutContext = null;

  const isSuperseded = (expected, expectedEpoch) => {
    if (typeof expectedEpoch === "number" && getLoginEpoch() !== expectedEpoch) return true;
    const curVer = getLastAuthoritativeSession() ?? { loginGeneration: 0, tokenVersion: 0 };
    const curSaved = getSaved();
    if (expected) {
      if (typeof expected.loginGeneration === "number") {
        if (curVer.loginGeneration > expected.loginGeneration) return true;
        if (
          curVer.loginGeneration === expected.loginGeneration &&
          typeof expected.tokenVersion === "number" &&
          curVer.tokenVersion > expected.tokenVersion
        ) {
          return true;
        }
      }
      if (curSaved?.sessionId && expected.sessionId && curSaved.sessionId !== expected.sessionId) return true;
      if (curSaved?.coreId && expected.coreId && curSaved.coreId !== expected.coreId) return true;
      if (curSaved?.origin && expected.origin && curSaved.origin !== expected.origin) return true;
    }
    return false;
  };

  return {
    clearVerifiedLogout() {
      verifiedLogoutContext = null;
    },
    getVerifiedLogoutContext() {
      return verifiedLogoutContext ? { ...verifiedLogoutContext } : null;
    },
    async handleDeviceStop() {
      const daemon = getDaemon();
      const stopEpoch = getLoginEpoch();
      const capturedSaved = getSaved();
      const capturedVer = getLastAuthoritativeSession() ?? { loginGeneration: 0, tokenVersion: 0 };
      const expectedIdentity =
        daemon && capturedSaved
          ? {
              origin: capturedSaved.origin,
              coreId: capturedSaved.coreId,
              sessionId: capturedSaved.sessionId,
              loginGeneration: capturedVer.loginGeneration,
              tokenVersion: capturedVer.tokenVersion,
              expectedCommandSeq: daemon.readCurrentCommandSeq(),
            }
          : undefined;
      if (daemon) {
        const res = await daemon.logout(60_000, expectedIdentity ? { expectedIdentity } : {});
        if (res?.skipped) {
          if (res.session?.token && res.session.origin) {
            await applyAuthoritativeSession(res.session, { broadcast: true }).catch(() => {});
          }
          return { skipped: true, reason: res.reason ?? "session_mismatch" };
        }
        if (isSuperseded(expectedIdentity, stopEpoch)) {
          return { skipped: true, reason: "session_mismatch" };
        }
        closeFloating?.();
        if (!res?.verified) {
          throw new Error("部分后台任务未能确认停止，请重试退出登录");
        }
        if (res?.revoked !== true) {
          throw new Error("本机后台已停止，但远端设备撤销尚未确认，请联网后重试或手动撤销");
        }
        const loggedGen = Number(
          res.session?.loginGeneration ?? expectedIdentity?.loginGeneration ?? capturedVer.loginGeneration ?? 0,
        );
        const loggedVer = Number(
          res.session?.tokenVersion ?? expectedIdentity?.tokenVersion ?? capturedVer.tokenVersion ?? 0,
        );
        await applyAuthoritativeSession(
          res.session ?? { state: "logged_out", loginGeneration: loggedGen, tokenVersion: loggedVer },
          { broadcast: false },
        ).catch(() => {});
        verifiedLogoutContext = {
          epoch: stopEpoch,
          ...(capturedSaved?.origin ? { origin: capturedSaved.origin } : {}),
          ...(capturedSaved?.coreId ? { coreId: capturedSaved.coreId } : {}),
          ...(capturedSaved?.sessionId ? { sessionId: capturedSaved.sessionId } : {}),
          loginGeneration: loggedGen,
          tokenVersion: loggedVer,
        };
        return {
          skipped: false,
          loggedOut: true,
          loginGeneration: loggedGen,
          tokenVersion: loggedVer,
        };
      }
      closeFloating?.();
      await getLegacyDevice()?.stop({ revoke: true });
      return { skipped: false, loggedOut: true };
    },
    async handleForgetLogin() {
      // Fast-path verified explicit logout (R6.02): if `handleDeviceStop()` just confirmed logout for THIS
      // exact session and NO newer Account B took over concurrently, clear storage and return to login page!
      if (verifiedLogoutContext) {
        const ctx = verifiedLogoutContext;
        verifiedLogoutContext = null;
        if (isSuperseded(ctx, ctx.epoch)) {
          return { kept: true, reason: "use_newer_token" };
        }
        bumpLoginEpoch();
        resetFloat?.();
        await clearCredentialsAndResetWindow();
        return { kept: false, reason: "explicit_logout" };
      }
      const daemon = getDaemon();
      const forgetEpoch = getLoginEpoch();
      const capturedSaved = getSaved();
      const capturedVer = getLastAuthoritativeSession() ?? { loginGeneration: 0, tokenVersion: 0 };
      const expectedIdentity = {
        origin: capturedSaved?.origin,
        coreId: capturedSaved?.coreId,
        sessionId: capturedSaved?.sessionId,
        loginGeneration: capturedVer.loginGeneration,
        tokenVersion: capturedVer.tokenVersion,
        ...(daemon ? { expectedCommandSeq: daemon.readCurrentCommandSeq() } : {}),
      };
      if (daemon) {
        let auth;
        try {
          auth = await daemon.checkSessionAuth(expectedIdentity);
        } catch {
          return { kept: true, reason: "ipc_error" };
        }
        if (isSuperseded(expectedIdentity, forgetEpoch)) {
          return { kept: true, reason: "use_newer_token" };
        }
        if (auth?.action === "use_newer_token" || auth?.action === "valid") {
          if (auth.session?.token && auth.session?.origin) {
            try {
              await applyAuthoritativeSession(auth.session, { broadcast: false });
            } catch {
              return { kept: true, reason: "cookie_sync_failed" };
            }
          }
          return { kept: true, reason: auth.action };
        }
        if (auth?.action !== "invalidated") {
          return { kept: true, reason: auth?.action ?? "network_error" };
        }
        let stopRes;
        try {
          stopRes = await daemon.stopAllAndVerify(60_000, { clearSession: true, expectedIdentity });
        } catch {
          return { kept: true, reason: "stop_ipc_error" };
        }
        if (!stopRes || stopRes.skipped) {
          if (stopRes?.session?.token && stopRes.session.origin) {
            await applyAuthoritativeSession(stopRes.session, { broadcast: true }).catch(() => {});
          }
          const isNewerSession =
            Boolean(stopRes?.skipped) &&
            (stopRes.reason === "session_mismatch" ||
              stopRes.session?.state === "active" ||
              isSuperseded(expectedIdentity, forgetEpoch));
          return {
            kept: true,
            reason: isNewerSession ? "use_newer_token" : (stopRes?.reason || "stop_unconfirmed"),
          };
        }
        if (!stopRes.verified) {
          const hasUnverifiedSessionClear =
            Array.isArray(stopRes.unverifiedTargets) &&
            stopRes.unverifiedTargets.some((item) => item && typeof item === "object" && item.kind === "session_clear");
          const receipt = stopRes.ledger?.clearedSessionReceipt;
          const stopSessionNewer =
            Boolean(stopRes.session) &&
            typeof expectedIdentity.loginGeneration === "number" &&
            typeof stopRes.session.loginGeneration === "number" &&
            (stopRes.session.loginGeneration > expectedIdentity.loginGeneration ||
              (stopRes.session.loginGeneration === expectedIdentity.loginGeneration &&
                typeof expectedIdentity.tokenVersion === "number" &&
                typeof stopRes.session.tokenVersion === "number" &&
                stopRes.session.tokenVersion > expectedIdentity.tokenVersion));
          if (stopSessionNewer || isSuperseded(expectedIdentity, forgetEpoch)) {
            return { kept: true, reason: "use_newer_token" };
          }
          const sessionClearedForTarget =
            stopRes.stage === "cleanup_partial_unknown" &&
            !hasUnverifiedSessionClear &&
            stopRes.session?.state !== "active" &&
            receipt != null &&
            receipt.commandSeq === stopRes.commandSeq &&
            matchesClearSessionTargetStrict(receipt.target, expectedIdentity);
          if (!sessionClearedForTarget) {
            return { kept: true, reason: "stop_unverified" };
          }
          // Session was confirmed invalidated AND its persisted credential was cleared for this exact identity/version,
          // while non-session process(es) remain unverified in desired-state.json for subsequent cleanup retry.
          // Exit the dead workspace and clear GUI cookies without marking process cleanup verified.
          bumpLoginEpoch();
          resetFloat?.();
          await clearCredentialsAndResetWindow();
          return { kept: false, reason: "session_cleared_cleanup_unverified" };
        }
        if (isSuperseded(expectedIdentity, forgetEpoch)) {
          return { kept: true, reason: "use_newer_token" };
        }
      } else {
        await getLegacyDevice()?.stop();
      }
      bumpLoginEpoch();
      resetFloat?.();
      await clearCredentialsAndResetWindow();
      return { kept: false };
    },
    async handleDisconnect() {
      const daemon = getDaemon();
      const disconnectEpoch = getLoginEpoch();
      const capturedSaved = getSaved();
      const capturedVer = getLastAuthoritativeSession() ?? { loginGeneration: 0, tokenVersion: 0 };
      const expectedIdentity =
        daemon && capturedSaved
          ? {
              origin: capturedSaved.origin,
              coreId: capturedSaved.coreId,
              sessionId: capturedSaved.sessionId,
              loginGeneration: capturedVer.loginGeneration,
              tokenVersion: capturedVer.tokenVersion,
              expectedCommandSeq: daemon.readCurrentCommandSeq(),
            }
          : undefined;
      if (daemon) {
        const res = await daemon.logout(60_000, expectedIdentity ? { expectedIdentity } : {});
        if (res?.skipped) {
          if (res.session?.token && res.session.origin) {
            await applyAuthoritativeSession(res.session, { broadcast: true }).catch(() => {});
          }
          return { skipped: true, reason: res.reason ?? "session_mismatch" };
        }
        if (isSuperseded(expectedIdentity, disconnectEpoch)) {
          return { skipped: true, reason: "session_mismatch" };
        }
        if (!res?.verified) throw new Error("部分后台任务未能确认停止，请重试退出登录");
        if (res?.revoked !== true) throw new Error("本机后台已停止，但远端设备撤销尚未确认，请联网后重试或手动撤销");
        if (res.session) {
          await applyAuthoritativeSession(res.session, { broadcast: false }).catch(() => {});
        }
      } else {
        await getLegacyDevice()?.stop({ revoke: true });
      }
      if (isSuperseded(expectedIdentity, disconnectEpoch)) {
        return { skipped: true, reason: "session_mismatch" };
      }
      if (capturedSaved && requestCoreLogout) {
        await requestCoreLogout(capturedSaved.origin, capturedSaved.token).catch(() => {});
      }
      // CRITICAL (S2.19): Final re-check AFTER awaiting `/api/auth/logout` and right BEFORE wiping
      // Chromium cookies/storage so an Account B login that completed during network wait is NEVER cleared!
      if (isSuperseded(expectedIdentity, disconnectEpoch)) {
        return { skipped: true, reason: "session_mismatch" };
      }
      verifiedLogoutContext = null;
      bumpLoginEpoch();
      resetFloat?.();
      await clearCredentialsAndResetWindow();
      return { skipped: false, loggedOut: true };
    },
  };
}

/**
 * Pure decision helper for the Windows Tray 「退出 NexBot」 confirmation dialog (§4.1).
 * Called BEFORE touching tray or arming `hardExitTimer`; cancel returns `"cancel"` with zero side effects.
 */
export async function promptWindowsQuitChoice({ showDialog, hasActiveSessionOrDaemon }) {
  if (!hasActiveSessionOrDaemon) return "detach_only";
  const result = await showDialog({
    type: "question",
    title: "退出 NexBot",
    message: "选择退出方式",
    buttons: ["仅关闭界面（后台继续）", "完全退出并停止后台", "取消"],
    defaultId: 0,
    cancelId: 2,
    noLink: true,
  });
  if (result?.response === 0) return "detach_only";
  if (result?.response === 1) return "stop_all";
  return "cancel";
}

/**
 * Observable GUI quit coordinator shared by `nex-client-main.mjs` and tests (S2.41).
 * Guarantees:
 * - `"cancel"` performs ZERO side effects (no tray destroy, no window hide, no timer arm, no IPC detach, no stop seq).
 * - `"detach_only"` immediately hides UI/tray via `onBeginQuit("detach_only")`, detaches GUI IPC, and quits the shell.
 * - `"stop_all"` immediately hides UI/tray via `onBeginQuit("stop_all")`, then runs `stopAllAndVerify()` asynchronously
 *   in the background before calling `quitApp()`, never blocking the user on a frozen window or modal alert.
 */
export function createWindowsQuitCoordinator({
  isBusy = () => false,
  hasActiveSessionOrDaemon,
  showDialog,
  onBeginQuit,
  stopAllAndVerify,
  showError,
  onStopUnverified,
  detachOnly,
  quitApp,
}) {
  let promptOpen = false;
  let backgroundStopTask = null;
  return async function requestUserQuit() {
    if (isBusy() || promptOpen || backgroundStopTask) return { action: "ignored" };
    promptOpen = true;
    try {
      const active = await Promise.resolve(hasActiveSessionOrDaemon()).catch(() => true);
      const choice = await promptWindowsQuitChoice({ hasActiveSessionOrDaemon: Boolean(active), showDialog });
      if (choice === "cancel") {
        return { action: "cancel" };
      }
      if (choice === "stop_all") {
        onBeginQuit?.("stop_all");
        const pending = Promise.resolve()
          .then(() => stopAllAndVerify())
          .catch((err) => ({
            verified: false,
            error: err instanceof Error ? err.message : String(err),
          }))
          .then((res) => {
            if (!res?.verified) {
              const detail = res?.error || "部分后台任务未能确认停止";
              if (onStopUnverified) onStopUnverified(detail, res);
              else if (showError) void Promise.resolve(showError("未能完全停止后台", detail)).catch(() => {});
            }
            quitApp();
            return res;
          })
          .finally(() => {
            backgroundStopTask = null;
          });
        backgroundStopTask = pending;
        return { action: "stop_all", pending };
      }
      onBeginQuit?.("detach_only");
      detachOnly();
      quitApp();
      return { action: "detach_only" };
    } finally {
      promptOpen = false;
    }
  };
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms).unref?.());
}

/**
 * Checks via `nexbot-win-ipc.exe --verify-file` whether `exePath` is Authenticode-signed,
 * strictly separating explicit unsigned results from helper failures/timeouts (S2.26 / S2.28).
 */
export function probeSelfCodeSignature({ winIpcHelper, exePath = process.execPath, platform = process.platform }) {
  if (platform !== "win32") return { ok: true, signed: false };
  if (!winIpcHelper || !existsSync(winIpcHelper)) {
    return { ok: false, signed: false, error: "Windows IPC verification helper missing" };
  }
  if (!exePath || !existsSync(exePath)) {
    return { ok: false, signed: false, error: "Executable path missing for signature check" };
  }
  try {
    const out = execFileSync(winIpcHelper, ["--verify-file", exePath], {
      encoding: "utf8",
      windowsHide: true,
      timeout: 5_000,
    });
    const trimmed = String(out ?? "").trim();
    if (trimmed.startsWith("{")) {
      const parsed = JSON.parse(trimmed);
      if (parsed && (parsed.signed === true || parsed.verified === true)) {
        return { ok: true, signed: true };
      }
      if (parsed && (parsed.signed === false || parsed.verified === false)) {
        return { ok: true, signed: false, reason: String(parsed.error || "unsigned") };
      }
      return { ok: false, signed: false, error: "Unexpected signature helper response payload" };
    }
    return { ok: true, signed: true };
  } catch (error) {
    const stdout = String(error?.stdout ?? "");
    const stderr = String(error?.stderr ?? "");
    // `nexbot-win-ipc.exe --verify-file` exits 1 with JSON `{ "signed": false, "thumbprint": "" }` when unsigned/untrusted,
    // whereas timeout (`ETIMEDOUT`), spawn failure, or corrupt output is an indeterminate verification failure (S2.28)!
    if (typeof error?.status === "number" && error.status === 1 && !error?.signal && stdout.trim().startsWith("{")) {
      try {
        const parsed = JSON.parse(stdout);
        if (parsed && (parsed.signed === false || parsed.verified === false)) {
          return { ok: true, signed: false, reason: String(parsed.error || "unsigned") };
        }
      } catch { /* fall through to failure */ }
    }
    return {
      ok: false,
      signed: false,
      error: `Self signature probe failed: ${stderr || (error instanceof Error ? error.message : String(error))}`,
    };
  }
}

/**
 * Resolves production IPC code-signature enforcement policy (S2.28):
 * - Signed ASAR anchor (`isPackaged && !fixtureMode && manifestSigned === true`) UNCONDITIONALLY requires
 *   code signatures — a runtime `NEX_ALLOW_UNSIGNED_DEV=1` env var CANNOT downgrade a signed release!
 * - Development / fixture disables enforcement; unsigned preview builds (`manifestSigned === false`)
 *   probe the helper and disable IPC Authenticode enforcement when the executable is genuinely unsigned,
 *   while still enforcing signatures if the executable is signed.
 * - Helper failures / timeouts NEVER downgrade signature enforcement (fail closed / throw!).
 */
export function resolveRequireCodeSignature({
  isPackaged,
  fixtureMode,
  manifestSigned,
  winIpcHelper,
  exePath = process.execPath,
  platform = process.platform,
  allowUnsignedDev = process.env.NEX_ALLOW_UNSIGNED_DEV === "1",
}) {
  if (!isPackaged || fixtureMode) return false;
  // Signed production anchor ALWAYS enforces signatures — NEVER overridable via runtime env var (S2.28)!
  if (manifestSigned === true) return true;
  if (allowUnsignedDev && manifestSigned === false) return false;
  if (platform !== "win32") return false;
  const probe = probeSelfCodeSignature({ winIpcHelper, exePath, platform });
  if (!probe.ok) {
    throw new Error(`无法验证客户端代码签名状态，已拒绝启动（${probe.error}）`);
  }
  if (probe.signed) return true;
  if (manifestSigned === false) return false;
  throw new Error("正式构建缺少有效代码签名，无法降级关闭 IPC 签名校验");
}

/** Backwards-compatible wrapper returning boolean (returns true on probe errors when packaged? kept for callers). */
export function detectSelfCodeSigned({ winIpcHelper, exePath = process.execPath, platform = process.platform }) {
  const probe = probeSelfCodeSignature({ winIpcHelper, exePath, platform });
  return probe.ok && probe.signed;
}

// -- Install-scope profile registry (S2.23 / S2.24) -----------------------------------------

function installRegistryPath({ installDir, localAppData = process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local") }) {
  const canonicalInstall = path.resolve(installDir).toLowerCase();
  const hash = createHash("sha256").update(canonicalInstall).digest("hex").slice(0, 24);
  return path.join(localAppData, "NexBotClient", "install-profiles", `${hash}.json`);
}

function isRegistryLockOwnerAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return error?.code === "EPERM";
  }
}

function readRegistryLockOwner(lockPath) {
  try {
    if (lstatSync(lockPath).isSymbolicLink()) return null;
    const parsed = JSON.parse(readFileSync(lockPath, "utf8"));
    if (parsed && Number.isInteger(parsed.pid) && typeof parsed.token === "string" && parsed.token.length > 0) {
      return parsed;
    }
  } catch { /* ignore */ }
  return null;
}

function publishRegistryLockAtomic(lockPath, payload) {
  const cand = `${lockPath}.${process.pid}.${randomBytes(4).toString("hex")}.cand`;
  try {
    writeFileSync(cand, payload, { mode: 0o600, flush: true });
    try {
      linkSync(cand, lockPath);
      return true;
    } catch (error) {
      if (error?.code === "EEXIST") return false;
      if (error?.code === "EXDEV" || error?.code === "ENOTSUP" || error?.code === "EPERM") {
        try {
          writeFileSync(lockPath, payload, { flag: "wx", mode: 0o600, flush: true });
          return true;
        } catch (wxErr) {
          if (wxErr?.code === "EEXIST") return false;
          throw wxErr;
        }
      }
      throw error;
    }
  } finally {
    try { unlinkSync(cand); } catch { /* ignore */ }
  }
}

function acquireRegistryLockSync(lockPath, timeoutMs = 2_000) {
  mkdirSync(path.dirname(lockPath), { recursive: true, mode: 0o700 });
  const deadline = Date.now() + timeoutMs;
  const token = randomBytes(16).toString("hex");
  const payload = JSON.stringify({ pid: process.pid, token, at: Date.now() });
  for (;;) {
    if (publishRegistryLockAtomic(lockPath, payload)) {
      return () => {
        try {
          // Verify exact owner token before unlinking so a slow writer NEVER removes a successor's lock (S2.24)!
          const cur = readRegistryLockOwner(lockPath);
          if (cur && cur.pid === process.pid && cur.token === token) {
            unlinkSync(lockPath);
          }
        } catch { /* ignore */ }
      };
    }
    try {
      const owner = readRegistryLockOwner(lockPath);
      if (owner) {
        // NEVER steal a lock from a still-live process regardless of age (S2.24)!
        if (!isRegistryLockOwnerAlive(owner.pid)) {
          const recheck = readRegistryLockOwner(lockPath);
          if (recheck && recheck.token === owner.token && !isRegistryLockOwnerAlive(recheck.pid)) {
            unlinkSync(lockPath);
            continue;
          }
        }
      }
      // If `owner` is null (unreadable/corrupt/unverifiable), NEVER steal by file age — wait & fail closed (S2.24)!
    } catch { /* retry */ }
    if (Date.now() >= deadline) {
      throw new Error(`Timed out waiting for install profile registry lock: ${lockPath}`);
    }
    // Synchronous short wait via Atomics.wait on a private buffer (lock held < 5ms).
    try {
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 15);
    } catch {
      const until = Date.now() + 15;
      while (Date.now() < until) { /* spin */ }
    }
  }
}

function discoverSiblingProfileDirsWithState(profileDir) {
  const discovered = [];
  if (!profileDir) return discovered;
  const resolved = path.resolve(profileDir);
  const parent = path.dirname(resolved);
  const base = path.basename(resolved).toLowerCase();
  const baseRoot = base.replace(/-.*$/, "");
  try {
    if (existsSync(parent)) {
      for (const entry of readdirSync(parent)) {
        const lower = entry.toLowerCase();
        if (lower === baseRoot || lower.startsWith(`${baseRoot}-`)) {
          const sib = path.join(parent, entry);
          if (existsSync(path.join(sib, "daemon")) || existsSync(path.join(sib, "devices"))) {
            discovered.push(path.resolve(sib));
          }
        }
      }
    }
  } catch { /* handled by caller */ }
  return discovered;
}

const MISSING_INSTALL_REGISTRY = "registry_missing_on_used_install";

// Registry keys and profile de-duplication already ignore Windows path casing.
function sameRegistryPath(recorded, expected) {
  return typeof recorded === "string" && recorded.toLowerCase() === expected.toLowerCase();
}

function writeInstallRegistryAtomic(file, bytes) {
  const tmp = `${file}.${process.pid}.${randomBytes(8).toString("hex")}.tmp`;
  try {
    writeFileSync(tmp, bytes, { mode: 0o600, flag: "wx" });
    renameSync(tmp, file);
  } catch (error) {
    if (error?.code !== "EEXIST") {
      try { unlinkSync(tmp); } catch { /* ignore */ }
    }
    throw error;
  }
}

export function registerInstallProfile({ installDir, profileDir, localAppData, lockTimeoutMs = 2_000 }) {
  if (!installDir || !profileDir) return;
  const regFile = installRegistryPath({ installDir, localAppData });
  const initMarker = `${regFile}.initialized`;
  const lockFile = `${regFile}.lock`;
  const normalized = path.resolve(profileDir);
  mkdirSync(path.dirname(regFile), { recursive: true, mode: 0o700 });
  const release = acquireRegistryLockSync(lockFile, lockTimeoutMs);
  try {
    let profiles = [];
    let incomplete = false;
    let incompleteReason;
    if (existsSync(regFile)) {
      if (lstatSync(regFile).isSymbolicLink()) {
        throw new Error(`Refusing symlinked install profile registry: ${regFile}`);
      }
      // Never wipe a corrupt registry to `[]` — fail loudly so unsafe swaps stay blocked (S2.24)!
      const parsed = JSON.parse(readFileSync(regFile, "utf8"));
      if (!parsed || parsed.version !== 1 || !Array.isArray(parsed.profiles)) {
        throw new Error(`Corrupt install profile registry: ${regFile}`);
      }
      for (const p of parsed.profiles) {
        if (typeof p !== "string" || !p.trim()) {
          throw new Error(`Corrupt install profile registry entry: ${regFile}`);
        }
        profiles.push(p);
      }
      if (parsed.incomplete === true) {
        incomplete = true;
        incompleteReason = typeof parsed.incompleteReason === "string" ? parsed.incompleteReason : "registry_incomplete";
        // Re-registering the current GUI must not turn a malformed record into a repairable one.
        if (incompleteReason === MISSING_INSTALL_REGISTRY && (!profiles.length || !sameRegistryPath(parsed.installDir, path.resolve(installDir)))) {
          incompleteReason = "registry_incomplete";
        }
      }
    } else if (
      existsSync(initMarker) ||
      hasUsedInstallStateWithoutRegistry({ fallbackProfileDir: normalized, localAppData, installDir })
    ) {
      // Legacy devices/ and a lost registry look alike. Sibling discovery cannot rule out
      // custom --profile paths elsewhere, so never silently declare this list complete (S2.24).
      incomplete = true;
      incompleteReason = MISSING_INSTALL_REGISTRY;
      for (const sib of discoverSiblingProfileDirsWithState(normalized)) {
        profiles.push(sib);
      }
    }
    const lowerSet = new Set(profiles.map((p) => path.resolve(p).toLowerCase()));
    if (!lowerSet.has(normalized.toLowerCase())) {
      profiles.push(normalized);
    }
    // NEVER truncate registered profiles (S2.24).
    const registry = {
      version: 1,
      installDir: path.resolve(installDir),
      profiles,
      ...(incomplete ? { incomplete: true, incompleteReason } : {}),
      updatedAt: Date.now(),
    };
    writeInstallRegistryAtomic(regFile, `${JSON.stringify(registry, null, 2)}\n`);
    if (!existsSync(initMarker)) {
      try { writeFileSync(initMarker, "1\n", { mode: 0o600 }); } catch { /* ignore */ }
    }
  } finally {
    release();
  }
}

function readDefaultRepairCandidate(regFile, installDir, profileDir) {
  if (!path.isAbsolute(installDir) || !path.isAbsolute(profileDir) || path.basename(profileDir) !== "NexBotClient") return null;
  try {
    if (!lstatSync(path.dirname(regFile)).isDirectory() || !lstatSync(regFile).isFile()) return null;
    const bytes = readFileSync(regFile);
    const reg = JSON.parse(bytes.toString("utf8"));
    if (reg?.version !== 1 || reg.incomplete !== true || reg.incompleteReason !== MISSING_INSTALL_REGISTRY) return null;
    if (!sameRegistryPath(reg.installDir, installDir) || !lstatSync(installDir).isDirectory() || !lstatSync(`${regFile}.initialized`).isFile()) return null;
    if (!Array.isArray(reg.profiles) || reg.profiles.length !== 1 || !sameRegistryPath(reg.profiles[0], profileDir)) return null;
    if (!lstatSync(profileDir).isDirectory()) return null;
    for (const name of ["daemon", "devices"]) {
      const state = lstatSync(path.join(profileDir, name), { throwIfNoEntry: false });
      if (state && !state.isDirectory()) return null;
    }
    // Even an unreadable sibling may own a running daemon. Fail closed on enumeration errors.
    const siblings = readdirSync(path.dirname(profileDir), { withFileTypes: true });
    if (siblings.some((entry) => !entry.isFile() && entry.name.toLowerCase().startsWith("nexbotclient-"))) return null;
    return { reg, bytes };
  } catch {
    return null;
  }
}

// An ordinary background retry must never act as confirmation that there are
// no custom --profile paths. The remote flow obtains a separate user decision.
export function canRepairDefaultInstallProfile({ installDir, profileDir, localAppData }) {
  return !!readDefaultRepairCandidate(installRegistryPath({ installDir, localAppData }), installDir, profileDir);
}

export async function repairDefaultInstallProfile({ installDir, profileDir, localAppData, confirm }) {
  const regFile = installRegistryPath({ installDir, localAppData });
  const before = readDefaultRepairCandidate(regFile, installDir, profileDir);
  if (!before || (await confirm()) !== true) return false;
  // No lock across a dialog. Recheck both the original bytes and the directory
  // inventory under the same lock as registerInstallProfile before replacing anything.
  const release = acquireRegistryLockSync(`${regFile}.lock`, 2_000);
  try {
    const current = readDefaultRepairCandidate(regFile, installDir, profileDir);
    if (!current || !current.bytes.equals(before.bytes)) return false;
    writeInstallRegistryAtomic(`${regFile}.${randomBytes(8).toString("hex")}.bak`, current.bytes);
    delete current.reg.incomplete;
    delete current.reg.incompleteReason;
    current.reg.updatedAt = Date.now();
    writeInstallRegistryAtomic(regFile, `${JSON.stringify(current.reg, null, 2)}\n`);
    return true;
  } finally {
    release();
  }
}

function hasUsedInstallStateWithoutRegistry({ fallbackProfileDir, localAppData, installDir }) {
  // Check if the install has ANY persisted profile/runtime state or prior init marker despite missing registry (S2.24)!
  if (installDir) {
    const regFile = installRegistryPath({ installDir, localAppData });
    if (existsSync(`${regFile}.initialized`)) return true;
  }
  const localRoot = localAppData || process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local");
  const runtimeCache = path.join(localRoot, "NexBotClient", "runtime");
  try {
    if (existsSync(runtimeCache) && readdirSync(runtimeCache).length > 0) return true;
  } catch {
    return true;
  }
  if (fallbackProfileDir) {
    const resolved = path.resolve(fallbackProfileDir);
    if (existsSync(path.join(resolved, "daemon")) || existsSync(path.join(resolved, "devices"))) {
      return true;
    }
    // Check sibling profile directories under the same userData parent (`baseRoot` and `baseRoot-*`)!
    const parent = path.dirname(resolved);
    const base = path.basename(resolved).toLowerCase();
    const baseRoot = base.replace(/-.*$/, "");
    try {
      if (existsSync(parent)) {
        for (const entry of readdirSync(parent)) {
          const lower = entry.toLowerCase();
          if (lower === baseRoot || lower.startsWith(`${baseRoot}-`)) {
            const sib = path.join(parent, entry);
            if (existsSync(path.join(sib, "daemon")) || existsSync(path.join(sib, "devices"))) {
              return true;
            }
          }
        }
      }
    } catch {
      return true;
    }
  }
  return false;
}

function pathExistsOrUnreadable(targetPath) {
  try {
    lstatSync(targetPath);
    return true;
  } catch (error) {
    return error?.code !== "ENOENT";
  }
}

/**
 * Checks under the install-profile registry lock — BEFORE `verifyPackagedRuntimeBeforeImport` creates
 * `NexBotClient/runtime` cache — whether an installation has NEVER been opened or used (S2.24).
 * Returns `{ cleanUnused: true }` ONLY when registry, `.initialized` marker, runtime cache, and
 * current/sibling profile `daemon/`/`devices/` directories are ALL absent; fails closed on lock timeout or error!
 */
export function checkUnusedCleanInstallBeforeStage({
  installDir,
  localAppData,
  fallbackProfileDir,
  lockTimeoutMs = 2_000,
}) {
  if (!installDir) return { cleanUnused: false, lockFailed: false, reason: "missing_install_dir" };
  const regFile = installRegistryPath({ installDir, localAppData });
  const initMarker = `${regFile}.initialized`;
  const lockFile = `${regFile}.lock`;
  let release;
  try {
    release = acquireRegistryLockSync(lockFile, lockTimeoutMs);
  } catch (error) {
    return {
      cleanUnused: false,
      lockFailed: true,
      reason: error instanceof Error ? error.message : String(error),
    };
  }
  try {
    if (pathExistsOrUnreadable(regFile)) return { cleanUnused: false, lockFailed: false, reason: "registry_exists" };
    if (pathExistsOrUnreadable(initMarker)) return { cleanUnused: false, lockFailed: false, reason: "init_marker_exists" };
    if (hasUsedInstallStateWithoutRegistry({ fallbackProfileDir, localAppData, installDir })) {
      return { cleanUnused: false, lockFailed: false, reason: "used_state_exists" };
    }
    return { cleanUnused: true, lockFailed: false };
  } catch (error) {
    return {
      cleanUnused: false,
      lockFailed: true,
      reason: error instanceof Error ? error.message : String(error),
    };
  } finally {
    release();
  }
}

/**
 * Single authoritative install-entry dispatcher shared by `electron/nex-client-main.mjs` and tests (S2.24 / S2.25).
 * Enforces exact mode ordering:
 * - `uninstallStopMode === true` (`--uninstall-stop`):
 *   NEVER calls `registerInstallProfile`!
 *   1. In non-fixture mode, acquires the registry lock FIRST via `checkUnusedCleanInstallBeforeStage`:
 *      - Never-opened fresh install -> returns `{ action: "exit_clean_unused", exitCode: 0 }` with ZERO
 *        `install-profiles.json`, ZERO `.initialized`, ZERO `NexBotClient/runtime` cache, ZERO verifier calls.
 *      - Lock timeout / corrupt / unreadable lock -> fails closed `{ action: "exit_failed", exitCode: 1 }`
 *        BEFORE staging runtime cache!
 *   2. In non-fixture mode, calls `listInstallProfilesStrict` BEFORE staging runtime cache:
 *      - Missing / corrupt / incomplete registry -> fails closed `{ action: "exit_failed", exitCode: 1 }`!
 *   3. Only when uninstall-stop actually has verified profiles to stop does it call `verifyRuntime` and return
 *      `{ action: "run_uninstall_stop", runtime, profiles }`.
 * - `uninstallStopMode === false` (normal GUI launch):
 *   1. In non-fixture mode, calls `registerInstallProfile` FIRST (throwing on failure in packaged mode)
 *      BEFORE `verifyRuntime` creates `NexBotClient/runtime`!
 *   2. Calls `verifyRuntime` (always in packaged mode; in dev mode only if `desktop-daemon.js` exists)
 *      and returns `{ action: "start_gui", runtime }`.
 */
export function resolveClientInstallEntry({
  uninstallStopMode = false,
  fixtureMode = false,
  isPackaged = false,
  installDir,
  profileDir,
  resourceRoot,
  version,
  localAppData,
  anchorPath,
  platform = process.platform,
  arch = process.arch,
  lockTimeoutMs = 2_000,
  verifyRuntime = verifyPackagedRuntimeBeforeImport,
}) {
  if (uninstallStopMode) {
    let profiles = [path.resolve(profileDir)];
    if (!fixtureMode) {
      const cleanUnused = checkUnusedCleanInstallBeforeStage({
        installDir,
        localAppData,
        fallbackProfileDir: profileDir,
        lockTimeoutMs,
      });
      if (cleanUnused.cleanUnused) {
        return { action: "exit_clean_unused", exitCode: 0 };
      }
      if (cleanUnused.lockFailed) {
        return {
          action: "exit_failed",
          exitCode: 1,
          reason: cleanUnused.reason || "install_profile_registry_lock_failed",
        };
      }
      const listedProfiles = listInstallProfilesStrict({
        installDir,
        localAppData,
        fallbackProfileDir: profileDir,
      });
      if (!listedProfiles.ok) {
        return {
          action: "exit_failed",
          exitCode: 1,
          reason: listedProfiles.error || "install_profile_registry_invalid",
        };
      }
      profiles = listedProfiles.profiles;
    }
    const runtime = verifyRuntime({
      resourceRoot,
      installDir,
      version,
      isPackaged,
      ...(localAppData !== undefined ? { localAppData } : {}),
      ...(anchorPath !== undefined ? { anchorPath } : {}),
      platform,
      arch,
    });
    if (!runtime?.daemonScript || !existsSync(runtime.daemonScript)) {
      return { action: "exit_failed", exitCode: 1, reason: "missing_daemon_script" };
    }
    return { action: "run_uninstall_stop", runtime, profiles };
  }

  // Normal GUI launch: register profile FIRST before staging `NexBotClient/runtime` cache (S2.24)!
  if (!fixtureMode) {
    if (isPackaged) {
      registerInstallProfile({ installDir, profileDir, localAppData, lockTimeoutMs });
    } else {
      try {
        registerInstallProfile({ installDir, profileDir, localAppData, lockTimeoutMs });
      } catch {
        /* dev unpackaged */
      }
    }
  }
  let runtime = null;
  if (isPackaged) {
    runtime = verifyRuntime({
      resourceRoot,
      installDir,
      version,
      isPackaged: true,
      ...(localAppData !== undefined ? { localAppData } : {}),
      ...(anchorPath !== undefined ? { anchorPath } : {}),
      platform,
      arch,
    });
  } else {
    const devDaemonFile = path.join(resourceRoot, "client-executor", "client-node", "desktop-daemon.js");
    if (existsSync(devDaemonFile)) {
      runtime = verifyRuntime({
        resourceRoot,
        installDir,
        version,
        isPackaged: false,
        ...(localAppData !== undefined ? { localAppData } : {}),
        ...(anchorPath !== undefined ? { anchorPath } : {}),
        platform,
        arch,
      });
    }
  }
  return { action: "start_gui", runtime };
}

export function listInstallProfilesStrict({ installDir, localAppData, fallbackProfileDir }) {
  const seen = new Map();
  const add = (dir) => {
    if (!dir) return;
    const resolved = path.resolve(dir);
    const key = resolved.toLowerCase();
    if (!seen.has(key)) seen.set(key, resolved);
  };
  add(fallbackProfileDir);
  if (installDir) {
    const regFile = installRegistryPath({ installDir, localAppData });
    try {
      const st = lstatSync(regFile);
      if (st.isSymbolicLink() || !st.isFile()) {
        return { ok: false, profiles: Array.from(seen.values()), error: "Install profile registry is a symlink or non-file" };
      }
      const parsed = JSON.parse(readFileSync(regFile, "utf8"));
      if (!parsed || parsed.version !== 1 || !Array.isArray(parsed.profiles)) {
        return { ok: false, profiles: Array.from(seen.values()), error: "Install profile registry schema invalid" };
      }
      for (const p of parsed.profiles) {
        if (typeof p !== "string" || !p.trim()) {
          return { ok: false, profiles: Array.from(seen.values()), error: "Install profile registry contains invalid profile entry" };
        }
        add(p);
      }
      if (parsed.incomplete === true) {
        return {
          ok: false,
          profiles: Array.from(seen.values()),
          error: typeof parsed.incompleteReason === "string"
            ? parsed.incompleteReason
            : "Install profile registry incomplete after loss",
        };
      }
    } catch (error) {
      if (error?.code === "ENOENT") {
        // Missing registry on an already-used install (persisted daemon/devices/runtime, init marker, or sibling profile)
        // MUST fail closed rather than silently skipping unregistered custom profiles (S2.24)!
        if (hasUsedInstallStateWithoutRegistry({ fallbackProfileDir, localAppData, installDir })) {
          return {
            ok: false,
            profiles: Array.from(seen.values()),
            error: "Install profile registry missing on an already-used installation",
          };
        }
      } else {
        return {
          ok: false,
          profiles: Array.from(seen.values()),
          error: error instanceof Error ? error.message : String(error),
        };
      }
    }
  }
  return { ok: true, profiles: Array.from(seen.values()) };
}

export function listInstallProfiles({ installDir, localAppData, fallbackProfileDir }) {
  return listInstallProfilesStrict({ installDir, localAppData, fallbackProfileDir }).profiles;
}

/**
 * Checks EVERY profile registered for `installDir` (fail-closed if the registry is corrupt/unreadable,
 * or if ANY profile has a live `runtime.lock`, pending cleanup, corrupt `desired-state.json`, or a
 * crashed `active`/`draining` ledger with persisted workspace/daemon state, S2.24 / R02).
 */
export async function hasAnyActiveProfileForInstall({
  daemonModule,
  installDir,
  localAppData,
  fallbackProfileDir,
  platform = process.platform,
}) {
  const listed = listInstallProfilesStrict({ installDir, localAppData, fallbackProfileDir });
  if (!listed.ok) return true;
  for (const profileDir of listed.profiles) {
    const locks = new daemonModule.ProfileLockManager(profileDir, { platform });
    const lock = await locks.inspectRuntimeLock();
    if (lock.active) return true;
    const ledgerRes = typeof locks.tryReadDesiredState === "function" ? locks.tryReadDesiredState() : { ok: true, ledger: locks.readDesiredState() };
    if (!ledgerRes.ok) return true;
    if (daemonModule.needsCleanupOnly(ledgerRes.ledger)) return true;
    // Dead lock + `active`/`draining` ledger with persisted state means crashed Daemon whose herdr-core/tasks
    // were never stopped/verified — MUST block unsafe swap (S2.24)!
    if (ledgerRes.ledger.desiredState === "active" || ledgerRes.ledger.desiredState === "draining") {
      const hasPersistedState =
        existsSync(locks.desiredStatePath) || existsSync(path.join(path.resolve(profileDir), "devices"));
      if (hasPersistedState) return true;
    }
  }
  return false;
}

/**
 * Verifies `$INSTDIR/resources/client-executor/runtime-manifest.json` using the trusted ASAR-anchored
 * verifier BEFORE dynamically importing `desktop-daemon.js` (S2.25 / S2.26).
 * In packaged mode, missing or invalid ASAR anchor or manifest/files ALWAYS throws (fail closed!).
 */
export function verifyPackagedRuntimeBeforeImport({
  resourceRoot,
  installDir,
  version,
  isPackaged,
  anchorPath,
  localAppData = process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local"),
  platform = process.platform,
  arch = process.arch,
}) {
  const sourceDir = path.join(resourceRoot, "client-executor");
  const requiredFiles = requiredRuntimeFilesForPlatform(platform);

  if (isPackaged) {
    const anchorRes = loadTrustedRuntimeAnchor(anchorPath);
    if (!anchorRes.ok || !anchorRes.anchor) {
      throw new Error(`客户端可信锚点校验失败（${anchorRes.error}），已拒绝启动`);
    }
    const anchor = anchorRes.anchor;
    if (anchor.platform !== platform || anchor.arch !== arch) {
      throw new Error(`客户端可信锚点平台不匹配（expected ${platform}/${arch}, got ${anchor.platform}/${anchor.arch}）`);
    }
    const verified = verifyRuntimeDirectoryTrusted(sourceDir, {
      expectedRootDigest: anchor.rootDigest,
      expectedPlatform: platform,
      expectedArch: arch,
      requiredFiles,
    });
    if (!verified.ok || !verified.manifest) {
      throw new Error(`客户端运行时完整性校验失败（${verified.error}），已拒绝启动`);
    }
    if (platform === "win32") {
      const shortHash = verified.manifest.rootDigest.slice(0, 16);
      const safeVer = String(version || verified.manifest.appVersion || "0.0.0").replace(/[^A-Za-z0-9._-]/g, "_");
      const targetDir = path.join(localAppData, "NexBotClient", "runtime", `executor-${safeVer}-${shortHash}`);
      const staged = stageRuntimeAtomicallyTrusted(sourceDir, targetDir, {
        installDir,
        expectedRootDigest: anchor.rootDigest,
        expectedPlatform: platform,
        expectedArch: arch,
        requiredFiles,
      });
      return {
        ...windowsDaemonPaths(staged.stagedDir),
        rootDigest: staged.manifest.rootDigest,
        manifestSigned: anchor.signed === true,
      };
    }
    return {
      runtimeDir: sourceDir,
      nodePath: process.execPath,
      daemonScript: path.join(sourceDir, "client-node", "desktop-daemon.js"),
      winIpcHelper: undefined,
      rootDigest: verified.manifest.rootDigest,
      manifestSigned: anchor.signed === true,
    };
  }

  // Dev / unpackaged checkout: verify manifest if present, otherwise locate built dist-personal files.
  const manifestPath = path.join(sourceDir, RUNTIME_MANIFEST_FILENAME);
  if (existsSync(manifestPath)) {
    const verified = verifyRuntimeDirectoryTrusted(sourceDir, {
      expectedPlatform: platform,
      expectedArch: arch,
      requiredFiles,
    });
    if (!verified.ok) {
      throw new Error(`开发版运行时清单校验失败：${verified.error}`);
    }
  }
  const winNode = path.join(sourceDir, "node.exe");
  return {
    runtimeDir: sourceDir,
    nodePath: platform === "win32" && existsSync(winNode) ? winNode : process.execPath,
    daemonScript: path.join(sourceDir, "client-node", "desktop-daemon.js"),
    winIpcHelper: platform === "win32" ? path.join(sourceDir, "win-helper", "nexbot-win-ipc.exe") : undefined,
    rootDigest: null,
    manifestSigned: false,
  };
}

// Packaged launches, update candidates and rollback snapshots have the same executor layout.
export function windowsDaemonPaths(runtimeDir) {
  return {
    runtimeDir,
    nodePath: path.join(runtimeDir, "node.exe"),
    daemonScript: path.join(runtimeDir, "client-node", "desktop-daemon.js"),
    winIpcHelper: path.join(runtimeDir, "win-helper", "nexbot-win-ipc.exe"),
  };
}

export const STOPPED_RESUME_NETWORK_ERROR = "网络暂不可用，点击重新连接或稍后重试";

/**
 * Attempts to resume a `stopped` Daemon that still holds an unexpired persisted `session.bin`.
 * Separates confirmed invalidation (`session_invalidated` / `no_valid_session`) from transient
 * network/proxy/IPC errors (`session_verify_failed` or thrown errors) so the GUI preserves
 * one-click retry (`canRetry`) instead of silently treating the user as logged out.
 */
export async function attemptStoppedDaemonStartupResume(
  daemon,
  { interactive = true, autoRelaunch = false, expectedCommandSeq } = {},
) {
  const snapBefore = daemon?.sessionSnapshot?.();
  const hintFromSnap = (s) => {
    if (!s || typeof s !== "object") return undefined;
    const hint = {
      ...(typeof s.origin === "string" && s.origin ? { origin: s.origin } : {}),
      ...(typeof s.name === "string" && s.name ? { name: s.name } : {}),
    };
    return Object.keys(hint).length > 0 ? hint : undefined;
  };
  let resumed;
  try {
    resumed = await daemon.resumeActive({
      interactive,
      autoRelaunch,
      ...(typeof expectedCommandSeq === "number" ? { expectedCommandSeq } : {}),
    });
  } catch {
    const snapAfter = daemon?.sessionSnapshot?.() ?? snapBefore;
    const canRetry = Boolean(
      (snapAfter?.state === "stopped" && snapAfter.hasPersistedSession) ||
      (snapBefore?.state === "stopped" && snapBefore.hasPersistedSession),
    );
    return {
      status: "retryable",
      canRetry,
      reason: "ipc_or_network_error",
      error: STOPPED_RESUME_NETWORK_ERROR,
      hint: hintFromSnap(snapAfter) ?? hintFromSnap(snapBefore),
    };
  }
  if (resumed?.resumed && resumed.session?.state === "active") {
    return { status: "resumed", canRetry: false, session: resumed.session };
  }
  const latestSnap =
    (resumed?.session && typeof resumed.session === "object" ? resumed.session : null) ??
    daemon?.sessionSnapshot?.() ??
    snapBefore;
  if (latestSnap?.state === "active" && latestSnap.token && latestSnap.origin) {
    return { status: "resumed", canRetry: false, session: latestSnap };
  }
  const reason = typeof resumed?.reason === "string" ? resumed.reason : "";
  if (reason === "session_invalidated" || reason === "no_valid_session") {
    return {
      status: "invalidated",
      canRetry: false,
      reason,
      error: reason === "session_invalidated" ? "登录已失效，请重新登录" : "",
    };
  }
  const canRetry = Boolean(latestSnap?.state === "stopped" && latestSnap.hasPersistedSession);
  return {
    status: "retryable",
    canRetry,
    reason: reason || "session_verify_failed",
    error: STOPPED_RESUME_NETWORK_ERROR,
    hint: hintFromSnap(latestSnap) ?? hintFromSnap(snapBefore),
  };
}

export const DAEMON_LOG_MAX_BYTES = 2 * 1024 * 1024;

/**
 * Opens `<profileDir>/daemon/daemon.log` (`0o600`, append) with single-backup 2 MB rotation
 * (`daemon.log` -> `daemon.log.1`). Refuses symlinks and returns `null` on any error so callers
 * gracefully fall back to `stdio: "ignore"` without ever blocking Daemon startup.
 */
export function openDaemonLogFd(profileDir, maxBytes = DAEMON_LOG_MAX_BYTES) {
  if (!profileDir || typeof profileDir !== "string") return null;
  try {
    const resolvedProfile = path.resolve(profileDir);
    try {
      if (lstatSync(resolvedProfile).isSymbolicLink()) return null;
    } catch (err) {
      if (err?.code !== "ENOENT") return null;
    }
    const daemonDir = path.join(resolvedProfile, "daemon");
    try {
      const dirStat = lstatSync(daemonDir);
      if (dirStat.isSymbolicLink() || !dirStat.isDirectory()) return null;
    } catch (err) {
      if (err?.code !== "ENOENT") return null;
      mkdirSync(daemonDir, { recursive: true, mode: 0o700 });
    }
    const logPath = path.join(daemonDir, "daemon.log");
    const rotatedPath = path.join(daemonDir, "daemon.log.1");
    let needRotate = false;
    try {
      const logStat = lstatSync(logPath);
      if (logStat.isSymbolicLink() || !logStat.isFile()) return null;
      needRotate = logStat.size > maxBytes;
    } catch (err) {
      if (err?.code !== "ENOENT") return null;
    }
    if (needRotate) {
      try {
        const rotStat = lstatSync(rotatedPath);
        if (rotStat.isSymbolicLink() || !rotStat.isFile()) return null;
      } catch (err) {
        if (err?.code !== "ENOENT") return null;
      }
      try {
        renameSync(logPath, rotatedPath);
      } catch {
        try { unlinkSync(rotatedPath); } catch { /* ignore */ }
        try { renameSync(logPath, rotatedPath); } catch { /* keep appending if rotation fails */ }
      }
    }
    return openSync(logPath, "a", 0o600);
  } catch {
    return null;
  }
}

// Keep the daemon's identity, signature policy and working directory identical across restarts.
export function spawnClientDaemon({
  runtime, profileDir, profileName, endpoint, machineId, appVersion, guiExecutable,
  uninstallerExecutable, fixtureMode, requireCodeSignature, spawnImpl = spawn,
}, { autoRelaunch = false, cleanupOnly = false } = {}) {
  const args = [
    runtime.daemonScript,
    `--profile-dir=${profileDir}`,
    `--profile=${profileName}`,
    ...(endpoint ? [`--ipc-endpoint=${endpoint}`] : []),
    ...(runtime.winIpcHelper ? [`--win-ipc-helper=${runtime.winIpcHelper}`] : []),
    ...(machineId ? [`--machine-id=${machineId}`] : []),
    ...(appVersion ? [`--app-version=${appVersion}`] : []),
    ...(guiExecutable ? [`--gui-exe=${guiExecutable}`] : []),
    ...(uninstallerExecutable ? [`--uninstaller-exe=${uninstallerExecutable}`] : []),
    ...(fixtureMode ? ["--fixture"] : []),
    ...(cleanupOnly ? ["--cleanup-only"] : autoRelaunch ? ["--auto-relaunch"] : []),
    ...(requireCodeSignature ? ["--require-signature"] : []),
  ];
  const logFd = openDaemonLogFd(profileDir);
  try {
    // Spawn with cwd strictly OUTSIDE `$INSTDIR` (use os.tmpdir()) so NSIS updates never hit directory locks (§4.1).
    const child = spawnImpl(runtime.nodePath, args, {
      cwd: os.tmpdir(),
      detached: true,
      stdio: logFd !== null ? ["ignore", logFd, logFd] : "ignore",
      windowsHide: true,
      env: {
        ...process.env,
        NODE_USE_ENV_PROXY: process.env.NODE_USE_ENV_PROXY ?? "1",
        ...(runtime.nodePath === process.execPath ? { ELECTRON_RUN_AS_NODE: "1" } : {}),
        ...(fixtureMode ? { NEXBOT_FIXTURE: "1" } : {}),
      },
    });
    child.unref?.();
    return child;
  } finally {
    if (logFd !== null) {
      try { closeSync(logFd); } catch { /* ignore */ }
    }
  }
}

/** Backwards-compatible alias delegating to the trusted main-bundle verifier (S2.25). */
export function resolveDaemonRuntime({
  resourceRoot,
  installDir,
  version,
  isPackaged,
  localAppData = process.env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local"),
  platform = process.platform,
}) {
  return verifyPackagedRuntimeBeforeImport({
    resourceRoot,
    installDir,
    version,
    isPackaged,
    localAppData,
    platform,
  });
}

/**
 * GUI-side client for attaching to and controlling `desktop-daemon` over OS-authenticated private IPC.
 */
export class ClientDaemonController {
  constructor({
    daemonModule,
    profileDir,
    profileName = "default",
    runtime,
    machineId,
    appVersion,
    guiExecutable = process.execPath,
    uninstallerExecutable,
    fixtureMode = false,
    autoRelaunch = false,
    requireCodeSignature = false,
    safeStorage,
    getProtectedIdentities = () => [],
    onState = () => {},
    onSessionChanged = () => {},
    onDeviceRevoked = () => {},
    onRemoteUpgradeRequested = () => {},
    platform = process.platform,
    spawnImpl = spawn,
    endpoint,
    inspectServerSocket,
  }) {
    this.mod = daemonModule;
    this.profileDir = path.resolve(profileDir);
    this.profileName = profileName;
    this.runtime = runtime;
    this.machineId = machineId;
    this.appVersion = appVersion;
    this.guiExecutable = guiExecutable;
    this.uninstallerExecutable = uninstallerExecutable;
    this.fixtureMode = fixtureMode;
    this.autoRelaunch = autoRelaunch;
    this.requireCodeSignature = requireCodeSignature;
    this.safeStorage = safeStorage;
    this.getProtectedIdentities = getProtectedIdentities;
    this.onState = onState;
    this.onSessionChanged = onSessionChanged;
    this.onDeviceRevoked = onDeviceRevoked;
    this.onRemoteUpgradeRequested = onRemoteUpgradeRequested;
    this.platform = platform;
    this.spawnImpl = spawnImpl;
    this.inspectServerSocket = inspectServerSocket;

    this.locks = new daemonModule.ProfileLockManager(this.profileDir, { platform });
    this.client = null;
    this.lastState = { available: true, connected: false, status: "未连接" };
    this.lastSession = { state: "logged_out", loginGeneration: 0, tokenVersion: 0, refreshing: false };
    this.userSid = undefined;
    this.endpoint = endpoint ?? this.computeEndpoint();
    this.migrated = false;
    this.detached = false;
    this.reconnecting = null;
    this.lastUnscopedDeadlockRecovery = null;
  }

  computeEndpoint() {
    if (this.platform === "win32") {
      if (this.runtime?.winIpcHelper && existsSync(this.runtime.winIpcHelper)) {
        try {
          this.userSid = execFileSync(this.runtime.winIpcHelper, ["--current-user-sid"], {
            encoding: "utf8",
            windowsHide: true,
            timeout: 5_000,
          }).trim();
        } catch {
          this.userSid = undefined;
        }
      }
      return this.mod.resolveWindowsPipeName({
        userIdentity: this.userSid || os.userInfo().username,
        profileId: this.profileDir,
        fixtureMode: this.fixtureMode,
      });
    }
    return this.mod.resolveSafeUnixSocketPath({
      primaryDir: path.join(this.profileDir, "daemon"),
      profileId: this.profileDir,
      profileRoot: this.profileDir,
    });
  }

  state() {
    return this.lastState;
  }

  sessionSnapshot() {
    return this.lastSession;
  }

  /** Applies incoming `sessionChanged` or snapshot strictly monotonically by `(loginGeneration, tokenVersion)` (R05 / R6.02). */
  applySessionSnapshot(next) {
    if (!next || typeof next !== "object") return false;
    if (!isSessionVersionNewerOrEqual(next, this.lastSession)) return false;
    // Reject late equal-version `active` snapshots AFTER verified `logged_out`/`invalidated` at the same version (R6.02)!
    const sameVersion =
      next.loginGeneration === this.lastSession.loginGeneration &&
      next.tokenVersion === this.lastSession.tokenVersion;
    if (
      sameVersion &&
      next.state === "active" &&
      (this.lastSession.state === "logged_out" || this.lastSession.state === "invalidated")
    ) {
      return false;
    }
    const changed =
      next.state !== this.lastSession.state ||
      next.loginGeneration !== this.lastSession.loginGeneration ||
      next.tokenVersion !== this.lastSession.tokenVersion ||
      next.token !== this.lastSession.token;
    this.lastSession = { ...next };
    if (changed) this.onSessionChanged(this.lastSession);
    return true;
  }

  /** Runs lossless Windows DPAPI migration once before first daemon spawn when legacy Electron blobs exist (P1-02 / S2.31). */
  async ensureWindowsMigration() {
    if (this.migrated || this.platform !== "win32" || !this.safeStorage || !this.runtime?.winIpcHelper) return;
    if (!existsSync(this.runtime.winIpcHelper)) return;
    const lockInfo = await this.locks.inspectRuntimeLock();
    if (lockInfo.active) {
      // Daemon already holds runtime.lock and is running — skip migration, just attach!
      this.migrated = true;
      return;
    }
    const dpapi = this.mod.createWindowsDpapiCodec(this.runtime.winIpcHelper);
    const outcome = await this.mod.migrateWindowsProfileToDpapi({
      profileDir: this.profileDir,
      legacySafeStorage: this.safeStorage,
      dpapi,
    });
    if (!outcome.ok) {
      const reasons = [
        ...(outcome.files ?? []).filter((f) => f.status === "failed" && f.error).map((f) => f.error),
        ...(outcome.dbSpotChecks ?? []).filter((d) => !d.ok && d.error).map((d) => d.error),
      ];
      throw new Error(`凭据迁移校验失败，已保留原登录状态未改动（${reasons.join("; ") || "unknown"}）`);
    }
    this.migrated = true;
  }

  /** Checks whether a background Daemon is active or ledger is unverified/corrupt for this profile (S2.10 / R02). */
  async hasActiveBackgroundDaemon() {
    const lock = await this.locks.inspectRuntimeLock();
    if (lock.active) return true;
    const ledgerRes =
      typeof this.locks.tryReadDesiredState === "function"
        ? this.locks.tryReadDesiredState()
        : { ok: true, ledger: this.locks.readDesiredState() };
    if (!ledgerRes.ok) return true;
    return this.mod.needsCleanupOnly(ledgerRes.ledger);
  }

  spawnDaemonDetached({ autoRelaunch = this.autoRelaunch, cleanupOnly = false } = {}) {
    return spawnClientDaemon(this, { autoRelaunch, cleanupOnly });
  }

  /**
   * Clears a permanent unscoped offline-stop deadlock (`scopeKey === null`,
   * `targetStopState === "stopped_by_user"`, no pending cleanup or session-clear targets)
   * on an explicit interactive launch when no daemon holds `runtime.lock`.
   */
  async tryClearUnscopedUserStopDeadlock(ledger) {
    if (
      typeof this.mod.isUnscopedUserStopDeadlock !== "function" ||
      !this.mod.isUnscopedUserStopDeadlock(ledger)
    ) {
      return null;
    }
    const lockInfo = await this.locks.inspectRuntimeLock();
    if (lockInfo.active) return null;
    const resumed = await this.locks
      .submitResumeActive({
        loginGeneration: ledger.loginGeneration,
        tokenVersion: ledger.tokenVersion ?? 0,
        interactiveUserAction: true,
        autoRelaunch: false,
        expectedCommandSeq: ledger.commandSeq,
        reason: "interactive_resume_unscoped_stop_deadlock",
      })
      .catch(() => null);
    if (!resumed?.resumed) return null;
    this.lastUnscopedDeadlockRecovery = {
      fromSeq: ledger.commandSeq,
      toSeq: resumed.ledger.commandSeq,
    };
    return resumed.ledger;
  }

  /**
   * Connects to an already-running Daemon (or spawns one if allowed), using subscribe-before-snapshot
   * ordering so no `sessionChanged` rotation event between connect and snapshot is ever missed (R05).
   */
  async ensureConnected({ spawnIfNeeded = true, autoRelaunch = this.autoRelaunch, interactive = !autoRelaunch } = {}) {
    if (this.detached) return null;
    if (this.client?.isConnected) return this.client;
    if (this.reconnecting) return this.reconnecting;

    this.reconnecting = (async () => {
      await this.ensureWindowsMigration();

      const tryAttach = async () => {
        const cli = new this.mod.DaemonIpcClient({
          endpoint: this.endpoint,
          platform: this.platform,
          winIpcHelperPath: this.runtime?.winIpcHelper,
          ...(this.inspectServerSocket ? { inspectServerSocket: this.inspectServerSocket } : {}),
          verifyServerPeer: (peer) => this.verifyDaemonPeer(peer),
          onEvent: (event, payload) => {
            if (event === "state" && payload && typeof payload === "object") {
              this.lastState = payload;
              this.onState(payload);
            } else if (event === "sessionChanged") {
              this.applySessionSnapshot(payload);
            } else if (event === "deviceRevoked") {
              this.onDeviceRevoked(payload);
            } else if (event === "remoteUpgradeRequested") {
              this.onRemoteUpgradeRequested(payload);
            }
          },
          onClose: () => {
            if (this.client === cli) this.client = null;
          },
        });
        await cli.connect(3_000);
        // Subscribe FIRST so live push events arrive while snapshot is being fetched (R05).
        const sub = await cli.call("subscribe", {}, 5_000);
        this.client = cli;
        if (sub?.state && typeof sub.state === "object") {
          this.lastState = sub.state;
          this.onState(sub.state);
        }
        if (sub?.session) {
          this.applySessionSnapshot(sub.session);
        }
        await this.syncProtectedIdentities().catch(() => {});
        return cli;
      };

      try {
        return await tryAttach();
      } catch {
        if (!spawnIfNeeded) return null;
      }

      const ledgerRes =
        typeof this.locks.tryReadDesiredState === "function"
          ? this.locks.tryReadDesiredState()
          : { ok: true, ledger: this.locks.readDesiredState() };
      if (!ledgerRes.ok) {
        throw new Error(`后台状态文件损坏：${ledgerRes.error}`);
      }
      if (autoRelaunch && this.mod.isStopDesired(ledgerRes.ledger)) {
        // `--auto-relaunch` MUST NEVER revive a `stopped_by_user` daemon (R03).
        return null;
      }

      let recoveredUnscopedDeadlock = false;
      if (interactive && !autoRelaunch) {
        const recovered = await this.tryClearUnscopedUserStopDeadlock(ledgerRes.ledger);
        if (recovered) recoveredUnscopedDeadlock = true;
      }

      this.spawnDaemonDetached({ autoRelaunch });
      const deadline = Date.now() + 10_000;
      while (Date.now() < deadline && !this.detached) {
        await sleep(150);
        try {
          return await tryAttach();
        } catch {
          if (!recoveredUnscopedDeadlock && interactive && !autoRelaunch) {
            const postRes =
              typeof this.locks.tryReadDesiredState === "function"
                ? this.locks.tryReadDesiredState()
                : { ok: true, ledger: this.locks.readDesiredState() };
            if (postRes.ok) {
              const recovered = await this.tryClearUnscopedUserStopDeadlock(postRes.ledger);
              if (recovered) {
                recoveredUnscopedDeadlock = true;
                this.spawnDaemonDetached({ autoRelaunch: false });
              }
            }
          }
        }
      }
      return null;
    })();

    try {
      return await this.reconnecting;
    } finally {
      this.reconnecting = null;
    }
  }

  /** Strict fail-closed reverse peer identity verification (S2.28). */
  verifyDaemonPeer(peer) {
    if (!peer || !Number.isInteger(peer.pid) || peer.pid <= 1) return false;
    if (this.platform === "win32") {
      if (!this.userSid || !peer.sid || peer.sid.toLowerCase() !== this.userSid.toLowerCase()) return false;
      if (!this.fixtureMode) {
        if (!this.runtime?.nodePath || !peer.executablePath) return false;
        if (path.resolve(peer.executablePath).toLowerCase() !== path.resolve(this.runtime.nodePath).toLowerCase()) {
          return false;
        }
      }
      if (this.requireCodeSignature && peer.authenticodeVerified !== true) return false;
    }
    return true;
  }

  async syncProtectedIdentities() {
    if (!this.client?.isConnected) return;
    const identities = this.getProtectedIdentities();
    await this.client.call("sync_protected_identities", { identities }, 5_000);
  }

  /** Reads the authoritative `commandSeq` from live state or strictly from `desired-state.json` on disk (S2.16). */
  readCurrentCommandSeq() {
    if (typeof this.lastState?.commandSeq === "number") return this.lastState.commandSeq;
    return this.locks.readDesiredState().commandSeq;
  }

  // A fast bind can publish a newer state between the snapshot taken by
  // set_session / resume_active and delivery of its IPC reply.
  applySessionReplyState(reply, before) {
    const snapshot = reply?.state;
    if (!snapshot) return;
    const current = this.lastState;
    if (current !== before && current.daemonPid === snapshot.daemonPid &&
        current.commandSeq >= snapshot.commandSeq && isSessionVersionNewerOrEqual(current, snapshot)) {
      reply.state = current;
      return;
    }
    this.lastState = snapshot;
    this.onState(snapshot);
  }

  async setSession(
    session,
    { interactive = true, isNewLogin = false, autoRelaunch = false, expectedCommandSeq, loginGeneration, tokenVersion } = {},
  ) {
    // Capture caller identity/version/commandSeq BEFORE `ensureConnected` so concurrent rotations or stops are never clobbered (S2.16).
    const capturedGen = typeof loginGeneration === "number" ? loginGeneration : this.lastSession.loginGeneration;
    const capturedVer = typeof tokenVersion === "number" ? tokenVersion : this.lastSession.tokenVersion;
    let capturedSeq =
      typeof expectedCommandSeq === "number" ? expectedCommandSeq : this.readCurrentCommandSeq();
    if (interactive) {
      // Clear any one-shot startup autoRelaunch flag once the user interactively logs in (S2.24).
      this.autoRelaunch = false;
    }
    const cli = await this.ensureConnected({ spawnIfNeeded: interactive || !autoRelaunch, autoRelaunch, interactive });
    if (!cli) throw new Error("后台服务未就绪");
    if (
      interactive &&
      !autoRelaunch &&
      this.lastUnscopedDeadlockRecovery &&
      this.lastUnscopedDeadlockRecovery.fromSeq === capturedSeq
    ) {
      capturedSeq = this.lastUnscopedDeadlockRecovery.toSeq;
    }
    const before = this.lastState;
    const res = await cli.call(
      "set_session",
      {
        session,
        interactive,
        isNewLogin,
        autoRelaunch,
        loginGeneration: capturedGen,
        tokenVersion: capturedVer,
        expectedCommandSeq: capturedSeq,
      },
      15_000,
    );
    this.applySessionReplyState(res, before);
    // CRITICAL (S2.34): Verify acceptance AND exact `(origin, coreId, sessionId)` identity BEFORE mutating
    // `this.lastSession` or firing `onSessionChanged` so rejected/mismatched replies NEVER pollute GUI state/cookies!
    if (!res || res.accepted === false) {
      return {
        ...(res && typeof res === "object" ? res : {}),
        accepted: false,
        session: this.sessionSnapshot(),
      };
    }
    if (res.session) {
      const identityMismatch =
        Boolean(session) &&
        (res.session.state !== "active" ||
          (session.origin && res.session.origin !== session.origin) ||
          (session.coreId && res.session.coreId !== session.coreId) ||
          (session.sessionId && res.session.sessionId !== session.sessionId));
      if (identityMismatch) {
        return {
          ...res,
          accepted: false,
          reason: "session_identity_mismatch",
          session: this.sessionSnapshot(),
        };
      }
      const applied = this.applySessionSnapshot(res.session);
      if (!applied) {
        // NEVER return `accepted: true` while substituting a newer/different session snapshot (S2.34)!
        return {
          ...res,
          accepted: false,
          reason: "superseded_by_newer_session",
          session: this.sessionSnapshot(),
        };
      }
    }
    return res;
  }

  /** Asks the authoritative Daemon to verify and resume its own persisted `daemon/session.bin` after manual reopen (S2.17). */
  async resumeActive({ interactive = true, autoRelaunch = false, expectedCommandSeq } = {}) {
    let capturedSeq =
      typeof expectedCommandSeq === "number" ? expectedCommandSeq : this.readCurrentCommandSeq();
    if (interactive) {
      this.autoRelaunch = false;
    }
    const cli = await this.ensureConnected({ spawnIfNeeded: interactive || !autoRelaunch, autoRelaunch, interactive });
    if (!cli) throw new Error("后台服务未就绪");
    if (
      interactive &&
      !autoRelaunch &&
      this.lastUnscopedDeadlockRecovery &&
      this.lastUnscopedDeadlockRecovery.fromSeq === capturedSeq
    ) {
      capturedSeq = this.lastUnscopedDeadlockRecovery.toSeq;
    }
    const before = this.lastState;
    const res = await cli.call(
      "resume_active",
      {
        interactive,
        autoRelaunch,
        expectedCommandSeq: capturedSeq,
      },
      15_000,
    );
    this.applySessionReplyState(res, before);
    if (!res || res.resumed === false) {
      return {
        ...(res && typeof res === "object" ? res : {}),
        resumed: false,
        session: this.sessionSnapshot(),
      };
    }
    if (res.session) {
      if (res.session.state !== "active") {
        return {
          ...res,
          resumed: false,
          reason: "session_identity_mismatch",
          session: this.sessionSnapshot(),
        };
      }
      const applied = this.applySessionSnapshot(res.session);
      if (!applied) {
        return {
          ...res,
          resumed: false,
          reason: "superseded_by_newer_session",
          session: this.sessionSnapshot(),
        };
      }
    }
    return res;
  }

  async checkSessionAuth(reported) {
    const cli = await this.ensureConnected({ spawnIfNeeded: false });
    if (!cli) return { action: "network_error", reason: "daemon_unreachable" };
    const res = await cli.call("check_session_auth", reported ?? {}, 15_000);
    if (res?.session) {
      // If a newer authoritative session already arrived via `sessionChanged`, NEVER hand back a stale V1 snapshot (S2.34)!
      const applied = this.applySessionSnapshot(res.session);
      if (!applied) {
        return { action: "use_newer_token", session: this.sessionSnapshot() };
      }
    }
    return res;
  }

  async setCliAgentsEnabled(enabled) {
    const cli = await this.ensureConnected({ spawnIfNeeded: false });
    if (!cli) throw new Error("后台服务未运行");
    const state = await cli.call("set_cli_agents", { enabled }, 30_000);
    this.lastState = state;
    this.onState(state);
    return state;
  }

  async setComputerEnabled(enabled) {
    const cli = await this.ensureConnected({ spawnIfNeeded: false });
    if (!cli) throw new Error("后台服务未运行");
    const state = await cli.call("set_computer", { enabled }, 30_000);
    this.lastState = state;
    this.onState(state);
    return state;
  }

  async reportUpgradeStatus(status) {
    const cli = await this.ensureConnected({ spawnIfNeeded: false });
    if (!cli) return false;
    try {
      await cli.call("report_upgrade_status", status, 5_000);
      return true;
    } catch {
      return false;
    }
  }

  async reconcile(callId, version) {
    const cli = await this.ensureConnected({ spawnIfNeeded: false });
    if (!cli) throw new Error("此电脑未连接");
    const state = await cli.call("reconcile", { callId, version }, 30_000);
    this.lastState = state;
    this.onState(state);
    return state;
  }

  /** Returns true when `this.lastSession` is an active session that has superseded or differs from `expected`. */
  isLiveSessionMismatchedOrNewer(expected) {
    if (!expected) return false;
    const live = this.lastSession;
    if (!live || live.state !== "active") return false;
    if (expected.origin && live.origin && live.origin !== expected.origin) return true;
    if (expected.coreId && live.coreId && live.coreId !== expected.coreId) return true;
    if (expected.sessionId && live.sessionId && live.sessionId !== expected.sessionId) return true;
    if (typeof expected.loginGeneration === "number") {
      if (live.loginGeneration > expected.loginGeneration) return true;
      if (
        live.loginGeneration === expected.loginGeneration &&
        typeof expected.tokenVersion === "number" &&
        live.tokenVersion > expected.tokenVersion
      ) {
        return true;
      }
    }
    return false;
  }

  /**
   * Logs out and verifies cleanup + conditional revocation, strictly bound to the initiator's sampled
   * `(origin, coreId, sessionId, loginGeneration, tokenVersion, expectedCommandSeq)` across reconnect,
   * live IPC, and offline `control.lock` fallback so a late logout for A can NEVER revoke or stop B (S2.18 / S2.19)!
   */
  async logout(timeoutMs = 60_000, { expectedIdentity } = {}) {
    const capturedIdentity = expectedIdentity
      ? {
          ...expectedIdentity,
          ...(typeof expectedIdentity.expectedCommandSeq === "number"
            ? {}
            : { expectedCommandSeq: this.readCurrentCommandSeq() }),
        }
      : this.lastSession &&
          (this.lastSession.origin ||
            this.lastSession.coreId ||
            this.lastSession.sessionId ||
            this.lastSession.loginGeneration > 0)
        ? {
            ...(this.lastSession.origin ? { origin: this.lastSession.origin } : {}),
            ...(this.lastSession.coreId ? { coreId: this.lastSession.coreId } : {}),
            ...(this.lastSession.sessionId ? { sessionId: this.lastSession.sessionId } : {}),
            loginGeneration: this.lastSession.loginGeneration,
            tokenVersion: this.lastSession.tokenVersion,
            expectedCommandSeq: this.readCurrentCommandSeq(),
          }
        : undefined;

    const cli = await this.ensureConnected({ spawnIfNeeded: false });
    // Re-check AFTER reconnect/attach: if Daemon already switched to Account B or rotated V2, skip immediately (S2.19)!
    if (this.isLiveSessionMismatchedOrNewer(capturedIdentity)) {
      return {
        stage: "skipped_session_mismatch",
        verified: false,
        skipped: true,
        reason: "session_mismatch",
        commandSeq: this.readCurrentCommandSeq(),
        unverifiedTargets: [],
        session: this.sessionSnapshot(),
      };
    }
    let seqBeforeIpc;
    if (cli) {
      const preRes = this.tryReadDesiredStateSafe();
      seqBeforeIpc = preRes.ok ? preRes.ledger.commandSeq : undefined;
      try {
        const res = await cli.call(
          "logout",
          capturedIdentity ? { expectedIdentity: capturedIdentity } : {},
          timeoutMs,
        );
        if (res?.skipped) {
          if (res.session) this.applySessionSnapshot(res.session);
          return res;
        }
        if (res?.session) {
          this.applySessionSnapshot(res.session);
        }
        return res;
      } catch {
        // IPC dropped or timed out while Daemon may already be executing this logout seq.
      }
    }
    const stopCondition = capturedIdentity
      ? {
          ...(capturedIdentity.origin ? { origin: capturedIdentity.origin } : {}),
          ...(capturedIdentity.coreId ? { coreId: capturedIdentity.coreId } : {}),
          ...(capturedIdentity.sessionId ? { sessionId: capturedIdentity.sessionId } : {}),
          loginGeneration: typeof capturedIdentity.loginGeneration === "number" ? capturedIdentity.loginGeneration : 0,
          tokenVersion: typeof capturedIdentity.tokenVersion === "number" ? capturedIdentity.tokenVersion : 0,
        }
      : null;
    let offline;
    if (cli) {
      const lock = await this.locks.inspectRuntimeLock().catch(() => ({ active: false }));
      const inFlight = this.findMatchingInFlightStopLedger(this.tryReadDesiredStateSafe(), seqBeforeIpc, {
        expectedIdentity: capturedIdentity,
        targetState: "logged_out",
        lockActive: Boolean(lock?.active),
      });
      if (inFlight) {
        offline = await this.waitForStopCleanup(inFlight.commandSeq, {
          timeoutMs,
          isConditional: stopCondition !== null || typeof capturedIdentity?.loginGeneration === "number",
          condGen: stopCondition?.loginGeneration ?? capturedIdentity?.loginGeneration,
          condVer: stopCondition?.tokenVersion ?? capturedIdentity?.tokenVersion,
          fallbackLedger: inFlight,
          requireLockRelease: false,
        });
      }
    }
    if (!offline) {
      offline = await this.submitOfflineStopAndWait("logged_out", "gui_logout_offline", timeoutMs, {
        ...(typeof capturedIdentity?.loginGeneration === "number"
          ? { maxLoginGeneration: capturedIdentity.loginGeneration }
          : {}),
        ...(typeof capturedIdentity?.tokenVersion === "number"
          ? { maxTokenVersion: capturedIdentity.tokenVersion }
          : {}),
        ...(typeof capturedIdentity?.expectedCommandSeq === "number"
          ? { expectedCommandSeq: capturedIdentity.expectedCommandSeq }
          : {}),
        stopCondition,
      });
    }
    if (offline?.skipped) {
      return offline;
    }
    // Offline fallback CANNOT confirm remote revocation unless pending-revokes and devices/ bindings are empty (S2.19 / R5.01)!
    let hasPendingRevokes = false;
    try {
      lstatSync(path.join(this.profileDir, "daemon", "pending-revokes.json"));
      hasPendingRevokes = true;
    } catch (error) {
      hasPendingRevokes = error?.code !== "ENOENT";
    }
    const devicesDir = path.join(this.profileDir, "devices");
    let hasDeviceBindings = false;
    try {
      const devStat = lstatSync(devicesDir);
      if (devStat.isSymbolicLink() || !devStat.isDirectory()) {
        hasDeviceBindings = true;
      } else {
        for (const entry of readdirSync(devicesDir)) {
          try {
            lstatSync(path.join(devicesDir, entry, "binding.bin"));
            hasDeviceBindings = true;
            break;
          } catch (bErr) {
            if (bErr?.code !== "ENOENT") {
              hasDeviceBindings = true;
              break;
            }
          }
        }
      }
    } catch (error) {
      hasDeviceBindings = error?.code !== "ENOENT";
    }
    const remoteConfirmed = !hasPendingRevokes && !hasDeviceBindings;
    if (remoteConfirmed && offline?.verified && offline?.ledger) {
      const nextGen = Math.max(this.lastSession.loginGeneration ?? 0, offline.ledger.loginGeneration ?? 0);
      const nextVer =
        nextGen > (this.lastSession.loginGeneration ?? 0)
          ? (offline.ledger.tokenVersion ?? 0)
          : Math.max(this.lastSession.tokenVersion ?? 0, offline.ledger.tokenVersion ?? 0);
      this.applySessionSnapshot({ state: "logged_out", loginGeneration: nextGen, tokenVersion: nextVer });
    }
    return {
      ...offline,
      revoked: remoteConfirmed,
      revokeStatus: remoteConfirmed ? "confirmed" : "unconfirmed",
      session: this.sessionSnapshot(),
    };
  }

  tryReadDesiredStateSafe() {
    return typeof this.locks.tryReadDesiredState === "function"
      ? this.locks.tryReadDesiredState()
      : { ok: true, ledger: this.locks.readDesiredState() };
  }

  matchesClearSessionTarget(target, expectedIdentity) {
    return matchesClearSessionTargetStrict(target, expectedIdentity);
  }

  /**
   * Detects when the Daemon already received and persisted our stop intent (or completed a matching stop
   * right before the IPC reply dropped), so we wait on/adopt THAT `commandSeq` instead of blindly bumping
   * `commandSeq` via `submitStopIntent` and triggering a redundant second scan or false `stop_preempted`.
   * For `clearSession: true`, requires exact identity/version proof on either `clearSessionTarget` (in-flight)
   * or `clearedSessionReceipt` (verified completion or settled credential clear during `partial_unknown`) —
   * never confusing an ordinary tray stop with a session clear.
   */
  findMatchingInFlightStopLedger(
    ledgerRes,
    seqBeforeIpc,
    { clearSession = false, expectedIdentity, targetState, lockActive = false } = {},
  ) {
    if (!ledgerRes?.ok || !ledgerRes.ledger) return null;
    const ledger = ledgerRes.ledger;
    if (!this.mod.isStopDesired(ledger)) return null;
    const seqAdvanced = typeof seqBeforeIpc === "number" && ledger.commandSeq > seqBeforeIpc;
    const cleanupActive = ledger.desiredState === "stopping" || ledger.cleanupOutcome === "in_progress";
    if (!seqAdvanced && !(lockActive && cleanupActive)) return null;
    if (
      targetState === "logged_out" &&
      ledger.targetStopState !== "logged_out" &&
      ledger.desiredState !== "logged_out"
    ) {
      return null;
    }
    if (clearSession) {
      const inFlightClearMatches = this.matchesClearSessionTarget(ledger.clearSessionTarget, expectedIdentity);
      const receiptClearMatches =
        ledger.clearedSessionReceipt?.commandSeq === ledger.commandSeq &&
        this.matchesClearSessionTarget(ledger.clearedSessionReceipt.target, expectedIdentity) &&
        (ledger.cleanupOutcome === "partial_unknown" ||
          (ledger.cleanupOutcome === "verified" && ledger.cleanupCompletedSeq >= ledger.commandSeq));
      if (!inFlightClearMatches && !receiptClearMatches) {
        return null;
      }
    }
    if (expectedIdentity && typeof expectedIdentity.loginGeneration === "number") {
      if (ledger.loginGeneration > expectedIdentity.loginGeneration) return null;
      if (
        ledger.loginGeneration === expectedIdentity.loginGeneration &&
        typeof expectedIdentity.tokenVersion === "number" &&
        (ledger.tokenVersion ?? 0) > expectedIdentity.tokenVersion
      ) {
        return null;
      }
    }
    return ledger;
  }

  /**
   * Stops Daemon AND all NexBot-launched Agent tasks in this scope, verifying cleanup (F01 / S2.18 / S2.09).
   * Closes the current IPC connection WITHOUT setting permanent `detached = true`, so same-process
   * re-login or retry after partial cleanup failure continues to work cleanly!
   * When `expectedIdentity` is provided (auth-invalidation stop), refuses stopping a newer/different session!
   */
  async stopAllAndVerify(timeoutMs = 60_000, { clearSession = false, expectedIdentity } = {}) {
    const cli = await this.ensureConnected({ spawnIfNeeded: false });
    if (this.isLiveSessionMismatchedOrNewer(expectedIdentity)) {
      return {
        stage: "skipped_session_mismatch",
        verified: false,
        skipped: true,
        reason: "session_mismatch",
        commandSeq: this.readCurrentCommandSeq(),
        unverifiedTargets: [],
        session: this.sessionSnapshot(),
      };
    }
    let seqBeforeIpc;
    if (cli) {
      const preRes = this.tryReadDesiredStateSafe();
      seqBeforeIpc = preRes.ok ? preRes.ledger.commandSeq : undefined;
      try {
        const res = await cli.call(
          "stop_all",
          { clearSession, ...(expectedIdentity ? { expectedIdentity } : {}) },
          timeoutMs,
        );
        if (res?.skipped) {
          if (res.session) this.applySessionSnapshot(res.session);
          return res;
        }
        this.closeConnection();
        return res;
      } catch {
        // IPC dropped or timed out while daemon may still be executing cleanup for our commandSeq.
      }
    }
    // Check whether the live/just-exited Daemon already recorded and is executing our stop intent
    // BEFORE incrementing `commandSeq` via `submitOfflineStopAndWait` (avoids superseded second scan & split-brain).
    if (cli) {
      const lock = await this.locks.inspectRuntimeLock().catch(() => ({ active: false }));
      const inFlight = this.findMatchingInFlightStopLedger(this.tryReadDesiredStateSafe(), seqBeforeIpc, {
        clearSession,
        expectedIdentity,
        targetState: "stopped_by_user",
        lockActive: Boolean(lock?.active),
      });
      if (inFlight) {
        const waited = await this.waitForStopCleanup(inFlight.commandSeq, {
          timeoutMs,
          isConditional: Boolean(expectedIdentity),
          condGen: expectedIdentity?.loginGeneration,
          condVer: expectedIdentity?.tokenVersion,
          fallbackLedger: inFlight,
          requireLockRelease: true,
        });
        if (!waited?.skipped) {
          this.closeConnection();
        }
        return waited;
      }
    }
    // Offline F01 path: pass conditional identity/version/seq AND `stopCondition` directly INTO `control.lock` `submitStopIntent`
    // so a concurrent login B or same-generation V2 rotation can NEVER be stopped or overwritten (S2.09 / S2.21)!
    const clearSessionTarget = clearSession
      ? expectedIdentity
        ? {
            mode: "matching",
            ...(expectedIdentity.origin ? { origin: expectedIdentity.origin } : {}),
            ...(expectedIdentity.coreId ? { coreId: expectedIdentity.coreId } : {}),
            ...(expectedIdentity.sessionId ? { sessionId: expectedIdentity.sessionId } : {}),
            ...(typeof expectedIdentity.loginGeneration === "number"
              ? { loginGeneration: expectedIdentity.loginGeneration }
              : {}),
            ...(typeof expectedIdentity.tokenVersion === "number"
              ? { tokenVersion: expectedIdentity.tokenVersion }
              : {}),
          }
        : { mode: "all" }
      : undefined;
    const stopCondition = expectedIdentity
      ? {
          ...(expectedIdentity.origin ? { origin: expectedIdentity.origin } : {}),
          ...(expectedIdentity.coreId ? { coreId: expectedIdentity.coreId } : {}),
          ...(expectedIdentity.sessionId ? { sessionId: expectedIdentity.sessionId } : {}),
          loginGeneration: typeof expectedIdentity.loginGeneration === "number" ? expectedIdentity.loginGeneration : 0,
          tokenVersion: typeof expectedIdentity.tokenVersion === "number" ? expectedIdentity.tokenVersion : 0,
        }
      : null;
    const offlineRes = await this.submitOfflineStopAndWait("stopped_by_user", "gui_stop_all_ipc_offline", timeoutMs, {
      ...(typeof expectedIdentity?.loginGeneration === "number"
        ? { maxLoginGeneration: expectedIdentity.loginGeneration }
        : {}),
      ...(typeof expectedIdentity?.tokenVersion === "number"
        ? { maxTokenVersion: expectedIdentity.tokenVersion }
        : {}),
      ...(typeof expectedIdentity?.expectedCommandSeq === "number"
        ? { expectedCommandSeq: expectedIdentity.expectedCommandSeq }
        : {}),
      ...(clearSessionTarget ? { clearSessionTarget } : {}),
      stopCondition,
    });
    if (!offlineRes?.skipped) {
      this.closeConnection();
    }
    return offlineRes;
  }

  async waitForStopCleanup(
    targetSeq,
    {
      timeoutMs = 60_000,
      isConditional = false,
      condGen,
      condVer,
      fallbackLedger,
      requireLockRelease = true,
    } = {},
  ) {
    const deadline = Date.now() + timeoutMs;
    let cleanupSpawned = false;

    while (Date.now() < deadline) {
      const ledgerRes = this.tryReadDesiredStateSafe();
      if (!ledgerRes.ok) {
        return {
          stage: "cleanup_partial_unknown",
          verified: false,
          commandSeq: targetSeq,
          unverifiedTargets: [{ kind: "ledger", id: "desired-state", reason: ledgerRes.error }],
        };
      }
      const ledger = ledgerRes.ledger;
      // If the running/cold-start Daemon cancelled our stale conditional stop back to `active` OR a newer
      // generation/tokenVersion superseded it, report `skipped_session_mismatch` cleanly (S2.09 / S2.19)!
      if (isConditional) {
        const versionNewer =
          typeof condGen === "number" &&
          (ledger.loginGeneration > condGen ||
            (ledger.loginGeneration === condGen && typeof condVer === "number" && (ledger.tokenVersion ?? 0) > condVer));
        const cancelledConditional =
          ledger.commandSeq > targetSeq &&
          (ledger.desiredState === "active" ||
            (!this.mod.needsCleanupOnly(ledger) && String(ledger.reason || "").includes("superseded")));
        if (versionNewer || cancelledConditional) {
          return {
            stage: "skipped_session_mismatch",
            verified: false,
            skipped: true,
            reason: "session_mismatch",
            commandSeq: ledger.commandSeq,
            unverifiedTargets: [],
            ledger,
          };
        }
      }
      if (ledger.cleanupCompletedSeq >= targetSeq && ledger.cleanupOutcome === "verified") {
        if (!requireLockRelease) {
          return { stage: "cleanup_verified", verified: true, commandSeq: targetSeq, unverifiedTargets: [], ledger };
        }
        const lock = await this.locks.inspectRuntimeLock();
        if (!lock.active) {
          return { stage: "cleanup_verified", verified: true, commandSeq: targetSeq, unverifiedTargets: [], ledger };
        }
      }
      if (ledger.cleanupOutcome === "partial_unknown" && ledger.commandSeq === targetSeq) {
        return {
          stage: "cleanup_partial_unknown",
          verified: false,
          commandSeq: targetSeq,
          unverifiedTargets: ledger.unverifiedTargets,
          ledger,
        };
      }
      // If no live daemon holds runtime.lock, launch a restricted `--cleanup-only` pass to verify & close any lingering provenance (S3.46)!
      const lock = await this.locks.inspectRuntimeLock();
      if (!lock.active && this.mod.needsCleanupOnly(ledger) && this.runtime?.daemonScript && !cleanupSpawned) {
        cleanupSpawned = true;
        this.spawnDaemonDetached({ autoRelaunch: false, cleanupOnly: true });
      }
      await sleep(200);
    }

    const finalRes = this.tryReadDesiredStateSafe();
    const finalLedger = finalRes.ok ? finalRes.ledger : fallbackLedger;
    return {
      stage: finalLedger?.cleanupOutcome === "in_progress" ? "cleanup_in_progress" : "stop_recorded",
      verified: false,
      commandSeq: targetSeq,
      unverifiedTargets: finalLedger?.unverifiedTargets ?? [],
      ledger: finalLedger,
    };
  }

  async submitOfflineStopAndWait(
    targetState,
    reason,
    timeoutMs = 60_000,
    { maxLoginGeneration, maxTokenVersion, expectedCommandSeq, clearSessionTarget, stopCondition = null } = {},
  ) {
    const submitted = await this.locks.submitStopIntent({
      targetState,
      reason,
      ...(typeof maxLoginGeneration === "number" ? { maxLoginGeneration } : {}),
      ...(typeof maxTokenVersion === "number" ? { maxTokenVersion } : {}),
      ...(typeof expectedCommandSeq === "number" ? { expectedCommandSeq } : {}),
      ...(clearSessionTarget ? { clearSessionTarget } : {}),
      stopCondition,
    });
    if (submitted.skipped) {
      return {
        stage: "skipped_session_mismatch",
        verified: false,
        skipped: true,
        reason: submitted.reason ?? "session_mismatch",
        commandSeq: submitted.ledger.commandSeq,
        unverifiedTargets: [],
        ledger: submitted.ledger,
      };
    }
    return this.waitForStopCleanup(submitted.ledger.commandSeq, {
      timeoutMs,
      isConditional: stopCondition !== null || typeof maxLoginGeneration === "number",
      condGen: stopCondition?.loginGeneration ?? maxLoginGeneration,
      condVer: stopCondition?.tokenVersion ?? maxTokenVersion,
      fallbackLedger: submitted.ledger,
      requireLockRelease: true,
    });
  }

  /** Closes the current IPC connection while keeping the controller reconnectable (S2.18). */
  closeConnection() {
    if (this.client) {
      try { this.client.close(); } catch { /* ignore */ }
      this.client = null;
    }
  }

  /** Final GUI exit detach: closes IPC permanently WITHOUT stopping the background Daemon or running tasks. */
  detach() {
    this.detached = true;
    this.closeConnection();
  }
}

/**
 * Headless `--uninstall-stop` runner invoked by the Windows NSIS uninstaller (even when GUI is closed, R02 / S2.23 / S2.28).
 * NEVER shortcuts to `already_stopped` when `desiredState === "active"` with a dead `runtime.lock` (crashed Daemon
 * with surviving `herdr-core`!) — ALWAYS submits a stop intent and runs a locked cleanup-only pass unless the
 * ledger already has a verified stop completion for the current `commandSeq`.
 */
export async function runUninstallStopHeadless({
  daemonModule,
  profileDir,
  runtime,
  fixtureMode = false,
  requireCodeSignature = false,
  timeoutMs = 60_000,
  platform = process.platform,
}) {
  const controller = new ClientDaemonController({
    daemonModule,
    profileDir,
    runtime,
    fixtureMode,
    requireCodeSignature,
    platform,
  });
  const lockBefore = await controller.locks.inspectRuntimeLock();
  const ledgerRes =
    typeof controller.locks.tryReadDesiredState === "function"
      ? controller.locks.tryReadDesiredState()
      : { ok: true, ledger: controller.locks.readDesiredState() };
  if (!ledgerRes.ok) {
    return { verified: false, stage: "corrupt_ledger", error: ledgerRes.error };
  }
  const ledgerBefore = ledgerRes.ledger;
  const alreadyVerifiedStopped =
    !lockBefore.active &&
    !daemonModule.needsCleanupOnly(ledgerBefore) &&
    ledgerBefore.desiredState !== "active" &&
    ledgerBefore.desiredState !== "draining" &&
    (ledgerBefore.commandSeq === 0 ||
      (ledgerBefore.cleanupOutcome === "verified" && ledgerBefore.cleanupCompletedSeq >= ledgerBefore.commandSeq));

  // If the profile never even ran (no desired-state file and no devices dir), it is clean; otherwise
  // if `desiredState === "active"` with dead lock (crashed daemon), MUST submit stop & verify cleanup (S2.23)!
  const hasAnyState =
    existsSync(controller.locks.desiredStatePath) ||
    existsSync(path.join(path.resolve(profileDir), "devices"));
  if (!lockBefore.active && !hasAnyState) {
    return { verified: true, stage: "already_stopped" };
  }
  if (alreadyVerifiedStopped) {
    return { verified: true, stage: "already_stopped" };
  }

  if (lockBefore.active) {
    const seqBeforeIpc = ledgerBefore.commandSeq;
    try {
      // Strictly narrow IPC tier to `uninstall_stop` and NEVER subscribe to or read session credentials (R11).
      const cli = new daemonModule.DaemonIpcClient({
        endpoint: controller.endpoint,
        platform,
        narrowRole: "uninstall_stop",
        winIpcHelperPath: runtime?.winIpcHelper,
        verifyServerPeer: (peer) => controller.verifyDaemonPeer(peer),
      });
      await cli.connect(3_000);
      try {
        const res = await cli.call("uninstall_stop", {}, timeoutMs);
        cli.close();
        // Wait briefly for daemon process to release runtime.lock after sending its reply.
        const deadline = Date.now() + 5_000;
        while (Date.now() < deadline) {
          const lockAfter = await controller.locks.inspectRuntimeLock();
          if (!lockAfter.active) return { ...res, verified: res?.verified === true };
          await sleep(100);
        }
        return { ...res, verified: false };
      } finally {
        cli.close();
      }
    } catch {
      const lock = await controller.locks.inspectRuntimeLock().catch(() => ({ active: false }));
      const inFlight = controller.findMatchingInFlightStopLedger(controller.tryReadDesiredStateSafe(), seqBeforeIpc, {
        targetState: "stopped_by_user",
        lockActive: Boolean(lock?.active),
      });
      if (inFlight) {
        return controller.waitForStopCleanup(inFlight.commandSeq, {
          timeoutMs,
          fallbackLedger: inFlight,
          requireLockRelease: true,
        });
      }
      // Fall through to control.lock offline stop path (F01).
    }
  }
  return controller.submitOfflineStopAndWait("stopped_by_user", "uninstall_stop", timeoutMs);
}
