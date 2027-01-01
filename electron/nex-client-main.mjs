import { app, BrowserWindow, clipboard, dialog, ipcMain, Menu, nativeImage, powerMonitor, safeStorage, shell, Tray } from "electron";
import { execFile } from "node:child_process";
import { randomBytes, randomUUID, createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, unlinkSync, writeFileSync } from "node:fs";
import { writeFile } from "node:fs/promises";
import { isIP } from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { remoteClipboardWriteAllowed, trustedMicrophoneAllowed } from "./app-permissions.mjs";
import { assertFixtureChildPathSafe, isPrivateOrigin, resolveFixtureUserData, resolveRealOrAncestor } from "./fixture-isolation.mjs";
import { ClientDevice } from "./nex-client-device.mjs";
import {
  ClientDaemonController,
  STOPPED_RESUME_NETWORK_ERROR,
  attemptStoppedDaemonStartupResume,
  canRepairDefaultInstallProfile,
  createAuthoritativeSessionApplier,
  createRegistrationResumeGuard,
  createWindowsLogoutCoordinator,
  createWindowsQuitCoordinator,
  createWorkspaceFloatReadinessGate,
  hasAnyActiveProfileForInstall,
  listInstallProfilesStrict,
  repairDefaultInstallProfile,
  resolveClientInstallEntry,
  resolveRequireCodeSignature,
  runUninstallStopHeadless,
} from "./nex-client-daemon.mjs";
import { cancelCliRequest, forwardSessionRequest, installLocalUi } from "./nex-client-ui.mjs";
import { installClipboardImagePaste } from "./nex-client-clipboard.mjs";
import { localFileTarget, localMediaResponse, localMediaTarget } from "./nex-client-files.mjs";
import {
  ClientUpdater,
  buildUpdateRelaunchArgs,
  finalizeWindowsUpdateHandoffAfterBoot,
  handoffIssue,
  publicUpdateState,
  prepareWindowsUpdateHandoff,
  runInstallerAfterExit,
} from "./nex-client-update.mjs";
import { disableWindowsAutostart, enableWindowsAutostart } from "./win-autostart.mjs";
import { createClientTray } from "./nex-client-tray.mjs";
import { createClientFloat } from "./nex-client-float.mjs";
import { activateExistingWindow } from "./single-instance.mjs";
import { fetchModelCatalog } from "../shared/model-catalog.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const profile = process.argv.find((a) => a.startsWith("--profile="))?.slice(10);
let pendingAutoRelaunch = process.argv.includes("--auto-relaunch");
const backgroundUpgradeMode = process.argv.includes("--background-upgrade");
const uninstallStopMode = process.argv.includes("--uninstall-stop");
const fixtureMode = process.argv.includes("--fixture") || process.env.NEXBOT_FIXTURE === "1" || Boolean(process.env.NEX_CLIENT_SMOKE_OUTPUT);
const realAppData = resolveRealOrAncestor(app.getPath("appData"));
const productionUserData = path.join(realAppData, "NexBotClient");
let effectiveUserData = profile ? path.resolve(profile) : productionUserData;
let fixtureHadMarker = false;
if (fixtureMode) {
  try {
    const resolved = resolveFixtureUserData({
      profile,
      tmpDir: os.tmpdir(),
      appDataDir: app.getPath("appData"),
      pid: process.pid,
    });
    effectiveUserData = resolved.effectiveUserData;
    fixtureHadMarker = resolved.fixtureHadMarker;
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    process.exit(2);
  }
}
const profileName = fixtureMode || profile ? effectiveUserData : "default";
const fixtureHash = createHash("sha256").update(effectiveUserData).digest("hex").slice(0, 12);
const activeAppUserModelId = fixtureMode ? `com.nexbot.client.fixture.${fixtureHash}` : "com.nexbot.client";
app.setName(fixtureMode || (process.platform === "darwin" && profile) ? `NexBot Client Fixture ${fixtureHash}` : "NexBot Client");
app.setPath("userData", effectiveUserData);
if (process.platform === "win32") app.setAppUserModelId(activeAppUserModelId);
const defaultOrigin = process.env.NEX_CLIENT_DEFAULT_ORIGIN || "https://bot.nexorai.com.cn";
let device, daemon, daemonModule, dpapiCodec, updater, tray, quitting = false, shuttingDown = false, stopAllInFlight = false, installing = false;
let waitingForUpdateIdle = false, quitRequest, cancelUpdateWait, completedVersion;
let window, saved, origin, connectionError = "", resuming = false, loginEpoch = 0, repointed = false, needsCleanStorageOnResume = false;
let daemonResumePending = false, daemonResumeHint;
// The phone-code and browser sign-ins opened by client:login-start; their binding tokens never leave this process.
let pendingSms, pendingBrowser, pendingChoice, choiceTimer;
function clearChoice() {
  clearTimeout(choiceTimer);
  pendingChoice = undefined;
}
let lastAuthoritativeSession = { loginGeneration: 0, tokenVersion: 0 };
let floating;
const LOCAL_MEDIA_PREFIX = "/__nex-local-media/";
const localMediaTokens = new Map();
const registrationResume = createRegistrationResumeGuard({
  getSaved: () => saved,
  getDaemon: () => daemon,
  createId: () => randomUUID(),
});
function clearPendingRegistrationResume({ clearError = false } = {}) {
  registrationResume.clear();
  if (clearError) connectionError = "";
}
const floatGate = createWorkspaceFloatReadinessGate({
  isQuitting: () => quitting,
  getLoginEpoch: () => loginEpoch,
  getOrigin: () => origin,
  getSaved: () => saved,
  getDaemon: () => daemon,
  requestAuthStatus: (addr, token) => request(addr, "/api/auth/status", undefined, token),
  onReset: () => {
    floating?.close();
    tray?.refresh();
  },
  onReady: () => {
    tray?.refresh();
  },
});
const floatOrigin = () => floatGate.floatOrigin();
function resetFloat() { floatGate.reset(); }
function ensureWorkspaceReadyForFloat() { return floatGate.ensureReady(); }
let sensitiveClipboardTimer = null, sensitiveClipboardValue = "";
function clearSensitiveClipboard() {
  if (sensitiveClipboardTimer) { clearTimeout(sensitiveClipboardTimer); sensitiveClipboardTimer = null; }
  if (sensitiveClipboardValue) {
    try { if (clipboard.readText() === sensitiveClipboardValue) clipboard.clear(); } catch { /* ignore */ }
    sensitiveClipboardValue = "";
  }
}
let hardExitTimer = null;
const ensureProcessExits = (ms) => {
  if (hardExitTimer) return;
  hardExitTimer = setTimeout(() => {
    try { if (window && !window.isDestroyed()) window.destroy(); } catch { /* ignore */ }
    app.exit(0);
  }, ms);
  if (!installing) hardExitTimer.unref?.();
};
const quitApp = () => {
  stopAllInFlight = false;
  quitting = true;
  ensureProcessExits(installing ? 4000 : 5000);
  app.quit();
};
const hideUiImmediatelyForQuit = (choice) => {
  cancelUpdateWait?.();
  clearSensitiveClipboard();
  if (choice === "stop_all") {
    shuttingDown = true;
    stopAllInFlight = true;
  } else {
    quitting = true;
  }
  resetFloat();
  try { if (window && !window.isDestroyed()) window.hide(); } catch { /* ignore */ }
  tray?.destroy();
  tray = undefined;
};
// Tray "退出 NexBot" asks the user BEFORE touching tray or arming hardExitTimer; Cancel has ZERO side effects (§4.1 / S2.41).
// Choosing either quit option hides all windows/float/tray immediately while teardown runs asynchronously in the background.
const requestUserQuit = createWindowsQuitCoordinator({
  isBusy: () => quitting || shuttingDown || (installing && !waitingForUpdateIdle),
  hasActiveSessionOrDaemon: async () => {
    if (saved) return true;
    if (!daemon) return Boolean(saved && device);
    const probe = daemon.hasActiveBackgroundDaemon().catch(() => false);
    const bounded = new Promise((resolve) => setTimeout(() => resolve(true), 500).unref?.());
    return Boolean(await Promise.race([probe, bounded]));
  },
  showDialog: (opts) => (window && !window.isDestroyed() ? dialog.showMessageBox(window, opts) : dialog.showMessageBox(opts)),
  onBeginQuit: hideUiImmediatelyForQuit,
  stopAllAndVerify: async () => {
    if (daemon) {
      return daemon.stopAllAndVerify(90_000);
    }
    if (device) {
      await device.stop({ revoke: false }).catch(() => {});
    }
    return { verified: true };
  },
  onStopUnverified: (detail) => {
    console.warn("[nexbot-client] background stop did not fully verify before quit:", detail);
  },
  detachOnly: () => { daemon?.detach(); },
  quitApp,
});
const cancelled = Object.assign(new Error("已取消"), { cancelled: true });
const credentials = path.join(app.getPath("userData"), "connection.bin");
const clientInstanceFile = path.join(app.getPath("userData"), "client-instance-id");
const connectionPage = pathToFileURL(path.join(root, "electron", "client", "index.html")).href;
function readSavedCredentials() {
  if (!existsSync(credentials)) return undefined;
  const raw = readFileSync(credentials);
  if (daemonModule?.isDpapiEnvelope?.(raw) && dpapiCodec) {
    return JSON.parse(daemonModule.unwrapDpapiEnvelope(raw, dpapiCodec));
  }
  return JSON.parse(safeStorage.decryptString(raw));
}
function writeSavedCredentials(value) {
  if (fixtureMode) assertFixtureChildPathSafe(effectiveUserData, credentials);
  const text = JSON.stringify(value);
  if (daemonModule?.wrapDpapiEnvelope && dpapiCodec) {
    writeFileSync(credentials, daemonModule.wrapDpapiEnvelope(text, dpapiCodec), { mode: 0o600 });
    return;
  }
  writeFileSync(credentials, safeStorage.encryptString(text), { mode: 0o600 });
}
function validate(event, localOnly = false) {
  const url = event.senderFrame?.url;
  if (!window || event.sender !== window.webContents || event.senderFrame !== window.webContents.mainFrame || (url !== connectionPage && (localOnly || !origin || new URL(url).origin !== origin))) throw new Error("Invalid client sender");
}
function coreOrigin(value) {
  const url = new URL(value);
  const privateHost = ["localhost", "[::1]"].includes(url.hostname) || (isIP(url.hostname) === 4 && /^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(url.hostname));
  if (url.username || url.password || url.search || url.hash || url.pathname !== "/" || (url.protocol !== "https:" && !(url.protocol === "http:" && privateHost))) throw new Error("请填写 HTTPS 或私有网络 HTTP 的 Core 根地址");
  return url.origin;
}
async function request(address, route, data, token) {
  const response = await fetch(address + route, { method: data ? "POST" : "GET", headers: { ...(data ? { "Content-Type": "application/json" } : {}), ...(token ? { Authorization: `Bearer ${token}` } : {}) }, ...(data ? { body: JSON.stringify(data) } : {}), redirect: "error", signal: AbortSignal.timeout(15_000) });
  if (!response.ok) {
    const result = await response.json().catch(() => null);
    const errorText = result && typeof result === "object" && typeof result.error === "string" && result.error.trim()
      ? result.error
      : "无法连接 Core";
    throw Object.assign(new Error(errorText), { status: response.status });
  }
  let result;
  try {
    result = await response.json();
  } catch {
    throw Object.assign(new Error("服务暂时不可用，请稍后重试"), { status: 502 });
  }
  if (!result || typeof result !== "object" || Array.isArray(result)) {
    throw Object.assign(new Error("服务暂时不可用，请稍后重试"), { status: 502 });
  }
  return result;
}
// The cookie has no expiry, so Chromium never writes the token to disk (it is restored from connection.bin).
function setSessionCookie(address, token) {
  return window.webContents.session.cookies.set({ url: address, name: "nex", value: token, httpOnly: true, sameSite: "strict", secure: address.startsWith("https:"), path: "/" });
}
const sessionApplier = createAuthoritativeSessionApplier({
  fixtureMode,
  isOriginAllowed: isPrivateOrigin,
  shouldWriteCookie: (nextOrigin, expectedIdentity) =>
    Boolean(window && !window.isDestroyed() && (origin === nextOrigin || expectedIdentity?.origin === nextOrigin)),
  setSessionCookie: (nextOrigin, token) => setSessionCookie(nextOrigin, token),
  onCommit: (snap, nextOrigin) => {
    logoutCoordinator?.clearVerifiedLogout();
    daemonResumePending = false;
    daemonResumeHint = undefined;
    const sameIdentity = Boolean(
      saved &&
      saved.origin === nextOrigin &&
      saved.coreId === snap.coreId &&
      saved.sessionId === snap.sessionId &&
      (!origin || origin === nextOrigin),
    );
    if (!sameIdentity) {
      localMediaTokens.clear();
      resetFloat();
    }
    if (registrationResume.clearIfDifferent({ origin: nextOrigin, coreId: snap.coreId, sessionId: snap.sessionId })) {
      connectionError = "";
    }
    saved = {
      ...(sameIdentity ? saved : {}),
      origin: nextOrigin,
      name: snap.name || (sameIdentity ? saved?.name : undefined) || os.hostname() || "此电脑",
      token: snap.token,
      coreId: snap.coreId,
      sessionId: snap.sessionId,
      expiresAt: snap.expiresAt,
    };
  },
  onBroadcast: (payload) => {
    if (window && !window.isDestroyed()) {
      window.webContents.send("nex:session-changed", payload);
    }
  },
});
function enqueueAuthoritativeSessionApply(snap, { broadcast = false, expectedIdentity } = {}) {
  return sessionApplier.apply(snap, { broadcast, expectedIdentity }).then((res) => {
    lastAuthoritativeSession = sessionApplier.getLastVersion();
    if (res?.applied && (res.state === "logged_out" || res.state === "invalidated" || res.state === "revoked")) {
      localMediaTokens.clear();
      clearPendingRegistrationResume({ clearError: true });
    }
    return res;
  });
}
const logoutCoordinator = createWindowsLogoutCoordinator({
  getDaemon: () => daemon,
  getLegacyDevice: () => device,
  getSaved: () => saved,
  getLoginEpoch: () => loginEpoch,
  bumpLoginEpoch: () => { loginEpoch++; },
  getLastAuthoritativeSession: () => lastAuthoritativeSession,
  applyAuthoritativeSession: (snap, opts) => enqueueAuthoritativeSessionApply(snap, opts),
  closeFloating: () => { floating?.close(); },
  resetFloat,
  requestCoreLogout: (addr, token) => request(addr, "/api/auth/logout", {}, token),
  clearCredentialsAndResetWindow: async () => {
    resuming = false;
    daemonResumePending = false;
    daemonResumeHint = undefined;
    clearPendingRegistrationResume({ clearError: true });
    localMediaTokens.clear();
    if (existsSync(credentials)) unlinkSync(credentials);
    saved = undefined;
    origin = undefined;
    tray?.refresh();
    await window.webContents.session.clearStorageData();
    await window.loadURL(connectionPage);
  },
});
// The device refreshes the login before it expires; keep the saved credential and the window on the rotated token.
async function sessionRefreshed(next) {
  if (!saved || next.sessionId !== saved.sessionId || next.coreId !== saved.coreId) return;
  saved = { ...saved, token: next.token, expiresAt: next.expiresAt };
  writeSavedCredentials(saved);
  if (origin === saved.origin) await setSessionCookie(saved.origin, saved.token);
}
function clientInstanceId() {
  if (fixtureMode) assertFixtureChildPathSafe(effectiveUserData, clientInstanceFile);
  if (existsSync(clientInstanceFile)) return readFileSync(clientInstanceFile, "utf8").trim();
  const id = randomUUID();
  writeFileSync(clientInstanceFile, id, { mode: 0o600 });
  return id;
}
function webUrl(value) {
  try {
    const url = new URL(value);
    return ["http:", "https:"].includes(url.protocol) && !url.username && !url.password ? url.href : undefined;
  } catch { return undefined; }
}
/** What this client offers, in display order. Native `apple` belongs to the Apple apps only. */
const CLIENT_LOGIN_METHODS = ["password", "sms", "browser:google", "browser:apple"];
/** Core's `loginMethods` narrowed to the ones shown here; an old, unlinked or unreachable Core keeps email and password. */
function shownLoginMethods(identity) {
  const offered = identity?.version === 1 && identity.loginRequired === true && identity.initialized && Array.isArray(identity.loginMethods) ? identity.loginMethods : [];
  const shown = CLIENT_LOGIN_METHODS.filter((method) => offered.includes(method));
  return shown.length ? shown : ["password"];
}
/** The Core identity an account sign-in needs: protocol v1, HTTPS unless local, linked, and offering `method`. */
async function accountIdentity(address, method, epoch) {
  const identity = await request(address, "/api/client/identity");
  if (epoch !== loginEpoch) throw cancelled;
  if (identity.version !== 1 || !identity.coreId) throw new Error("Core 不支持客户端协议 v1");
  const host = new URL(address).hostname;
  const localFixture = ["127.0.0.1", "localhost", "[::1]"].includes(host) || (isIP(host) === 4 && /^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(host));
  if (!address.startsWith("https:") && !localFixture) throw new Error("账号登录需要 HTTPS 后端地址，请为服务配置 HTTPS 连接");
  if (identity.loginRequired !== true || !identity.loginMethods?.includes(method)) throw new Error(method === "password" ? "后端须启用 NexorAI 账号登录" : "该登录方式暂未开放");
  if (!identity.initialized) throw new Error("后端尚未关联账号，请先在服务器运行 init 完成初始化");
  return identity;
}
/**
 * Polls a browser sign-in until the user center has returned to Core. A 4xx
 * ends it (cancelled, expired or refused); a timeout, throttle, outage or
 * network drop is retried until the transaction expires.
 */
async function awaitBrowserLogin(pending, epoch) {
  const interval = Math.min(Math.max(Number(pending.pollIntervalSeconds) || 2, 1), 30) * 1000;
  const deadline = Number(pending.expiresAt) || Date.now() + 10 * 60_000;
  for (;;) {
    await new Promise((resolve) => setTimeout(resolve, interval));
    if (epoch !== loginEpoch) throw cancelled;
    if (Date.now() >= deadline) throw new Error("登录已超时，请重试");
    let result;
    try { result = await request(pending.address, "/api/auth/poll", { transactionId: pending.transactionId, bindingToken: pending.bindingToken }); }
    catch (error) {
      if (epoch !== loginEpoch) throw cancelled;
      const status = error.status ?? 0;
      if (status >= 400 && status < 500 && status !== 408 && status !== 429) throw error;
      continue;
    }
    if (epoch !== loginEpoch) throw cancelled;
    if (typeof result?.token === "string" || result?.status === "choose_account") return result;
  }
}
// Core may issue fresh transaction credentials after verification. Only display data crosses IPC.
function beginChoice(pending, result) {
  const { provider, transactionId, bindingToken, stepId, expiresAt } = result;
  if (provider !== pending.provider || ![transactionId, bindingToken, stepId].every((value) => typeof value === "string" && value.length) || !Number.isSafeInteger(expiresAt)) throw new Error("登录信息无效，请重新登录");
  if (pending === pendingSms) pendingSms = undefined;
  clearChoice();
  const remaining = expiresAt - Date.now();
  if (remaining <= 0) return { status: "expired" };
  pendingChoice = { address: pending.address, coreId: pending.coreId, name: pending.name, account: pending.account, transactionId, bindingToken, stepId, expiresAt };
  choiceTimer = setTimeout(clearChoice, remaining);
  return { status: "choose_account", provider, expiresAt };
}
async function applySignedInSession(candidate, { address, epoch, resume, capturedCommandSeq, capturedVersion, onCommitted }) {
  const isStartupAutoRelaunch = Boolean(resume && pendingAutoRelaunch);
  if (!resume) {
    // Explicit interactive login consumes any one-shot startup `--auto-relaunch` flag (S2.24).
    pendingAutoRelaunch = false;
  }
  if (daemon) {
    // Commit with authoritative Daemon FIRST BEFORE mutating global `saved`, cookies, or `origin` so a rejected
    // or superseded login NEVER mutates `saved` or writes a cross-origin token into another origin's Cookie (S2.34)!
    const setRes = await daemon.setSession(candidate, {
      interactive: !isStartupAutoRelaunch,
      isNewLogin: !resume,
      autoRelaunch: isStartupAutoRelaunch,
      loginGeneration: capturedVersion.loginGeneration,
      tokenVersion: capturedVersion.tokenVersion,
      ...(typeof capturedCommandSeq === "number" ? { expectedCommandSeq: capturedCommandSeq } : {}),
    });
    if (
      !setRes ||
      setRes.accepted !== true ||
      setRes.session?.state !== "active" ||
      !setRes.session.token ||
      setRes.session.origin !== address ||
      setRes.session.coreId !== candidate.coreId ||
      setRes.session.sessionId !== candidate.sessionId
    ) {
      throw new Error(setRes?.reason === "non_interactive_blocked" ? "后台已停止，请手动重新连接" : "后台会话状态已更新，请重试");
    }
    onCommitted?.({
      origin: setRes.session.origin,
      account: candidate.account,
      name: setRes.session.name || candidate.name,
      token: setRes.session.token,
      coreId: setRes.session.coreId,
      sessionId: setRes.session.sessionId,
      expiresAt: setRes.session.expiresAt,
    });
    if (epoch !== loginEpoch) throw cancelled;
    if (!resume || needsCleanStorageOnResume) {
      needsCleanStorageOnResume = true;
      localMediaTokens.clear();
      await window.webContents.session.clearStorageData({ storages: ["cookies", "localstorage", "indexdb", "websql", "filesystem", "serviceworkers", "cachestorage"] });
      needsCleanStorageOnResume = false;
    }
    const applied = await enqueueAuthoritativeSessionApply(setRes.session, {
      broadcast: false,
      expectedIdentity: { origin: address, coreId: candidate.coreId, sessionId: candidate.sessionId },
    });
    if (!applied?.applied) {
      throw new Error("后台会话状态已更新，请重试");
    }
    if (!resume) localMediaTokens.clear();
    origin = setRes.session.origin;
    connectionError = "";
    resuming = false;
    pendingSms = pendingBrowser = undefined;
  } else {
    const sameIdentity = Boolean(
      saved &&
      saved.origin === candidate.origin &&
      saved.coreId === candidate.coreId &&
      saved.sessionId === candidate.sessionId &&
      (!origin || origin === candidate.origin),
    );
    if (!resume || !sameIdentity) localMediaTokens.clear();
    // Resuming keeps the HTTP cache and the Agent view preferences in localStorage; a new login starts clean.
    if (!resume || needsCleanStorageOnResume) {
      needsCleanStorageOnResume = true;
      await window.webContents.session.clearStorageData({ storages: ["cookies", "localstorage", "indexdb", "websql", "filesystem", "serviceworkers", "cachestorage"] });
      needsCleanStorageOnResume = false;
    }
    await setSessionCookie(address, candidate.token);
    if (epoch !== loginEpoch) throw cancelled;
    if (!resume || !sameIdentity) localMediaTokens.clear();
    saved = candidate;
    if (!resume) writeSavedCredentials(saved);
    onCommitted?.(saved);
    origin = address;
    connectionError = "";
    resuming = false;
    pendingSms = pendingBrowser = undefined;
    if (epoch !== loginEpoch) throw cancelled;
    await device?.start(saved);
  }
  if (isStartupAutoRelaunch) pendingAutoRelaunch = false;
  if (epoch !== loginEpoch) throw cancelled;
  if (process.platform === "win32" && app.isPackaged && !fixtureMode) {
    // Enable per-user interactive login autostart (`HKCU\...\Run`, normalized default profile only, §4.1).
    enableWindowsAutostart({
      exePath: process.execPath,
      profileArg: profile,
      fixtureMode,
      isPackaged: app.isPackaged,
    });
  }
  // Keep floating window closed/unavailable until the main window confirms the session completed Step 4 nickname onboarding.
  resetFloat();
  await window.loadURL(origin + "/");
  clearPendingRegistrationResume();
  void updater?.check(origin, { background: true });
}
async function login(settings) {
  const epoch = loginEpoch;
  logoutCoordinator.clearVerifiedLogout();
  if (!daemon) await device?.stop();
  if (epoch !== loginEpoch) throw cancelled;
  const hasExpectedResumeIdentity = Boolean(settings.expectedOrigin || settings.expectedCoreId || settings.expectedSessionId);
  if (settings.resume && daemon && !hasExpectedResumeIdentity) {
    let snap = daemon.sessionSnapshot?.();
    if (!snap || (snap.state !== "active" && (daemonResumePending || snap.state === "stopped"))) {
      await daemon.ensureConnected({ spawnIfNeeded: true, autoRelaunch: false, interactive: true }).catch(() => null);
      if (epoch !== loginEpoch) throw cancelled;
      snap = daemon.sessionSnapshot?.();
    }
    if (snap?.state === "stopped" && snap.hasPersistedSession) {
      const outcome = await attemptStoppedDaemonStartupResume(daemon, {
        interactive: true,
        autoRelaunch: false,
        expectedCommandSeq: daemon.state()?.commandSeq,
      });
      if (epoch !== loginEpoch) throw cancelled;
      if (outcome.status === "resumed" && outcome.session?.token && outcome.session?.origin) {
        if (fixtureMode && !isPrivateOrigin(outcome.session.origin)) {
          throw new Error("Fixture mode only allows loopback or private-network Core origins");
        }
        daemonResumePending = false;
        daemonResumeHint = undefined;
        const nextSnap = outcome.session;
        saved = {
          ...(saved && saved.origin === nextSnap.origin && saved.coreId === nextSnap.coreId && saved.sessionId === nextSnap.sessionId ? saved : {}),
          origin: nextSnap.origin,
          name: nextSnap.name || saved?.name || os.hostname() || "此电脑",
          token: nextSnap.token,
          coreId: nextSnap.coreId,
          sessionId: nextSnap.sessionId,
          expiresAt: nextSnap.expiresAt,
        };
        sessionApplier.setLastVersion(
          { loginGeneration: nextSnap.loginGeneration ?? 0, tokenVersion: nextSnap.tokenVersion ?? 0 },
          "active",
        );
        lastAuthoritativeSession = sessionApplier.getLastVersion();
      } else if (outcome.status === "invalidated") {
        daemonResumePending = false;
        daemonResumeHint = undefined;
        saved = undefined;
        throw Object.assign(new Error(outcome.error || "登录已失效，请重新登录"), { status: 401 });
      } else {
        daemonResumePending = Boolean(outcome.canRetry);
        if (outcome.hint) daemonResumeHint = outcome.hint;
        throw new Error(outcome.error || STOPPED_RESUME_NETWORK_ERROR);
      }
    } else if (!saved && snap?.state === "active" && snap.token && snap.origin && (!fixtureMode || isPrivateOrigin(snap.origin))) {
      daemonResumePending = false;
      daemonResumeHint = undefined;
      saved = {
        origin: snap.origin,
        name: snap.name || os.hostname() || "此电脑",
        token: snap.token,
        coreId: snap.coreId,
        sessionId: snap.sessionId,
        expiresAt: snap.expiresAt,
      };
      sessionApplier.setLastVersion(
        { loginGeneration: snap.loginGeneration ?? 0, tokenVersion: snap.tokenVersion ?? 0 },
        "active",
      );
      lastAuthoritativeSession = sessionApplier.getLastVersion();
    }
  }
  const old = saved;
  // Capture commandSeq & session version at user-action start BEFORE any async network round-trips (S2.16).
  const capturedCommandSeq = daemon ? daemon.readCurrentCommandSeq() : undefined;
  const capturedVersion = { ...lastAuthoritativeSession };
  if (settings.resume && hasExpectedResumeIdentity) {
    if (
      !old ||
      (settings.expectedOrigin && old.origin !== settings.expectedOrigin) ||
      (settings.expectedCoreId && old.coreId !== settings.expectedCoreId) ||
      (settings.expectedSessionId && old.sessionId !== settings.expectedSessionId)
    ) {
      throw cancelled;
    }
  }
  const address = coreOrigin(settings.resume ? (saved?.origin || defaultOrigin) : (settings.origin || defaultOrigin));
  if (fixtureMode && !isPrivateOrigin(address)) {
    throw new Error("Fixture mode only allows loopback or private-network Core origins");
  }
  if (fixtureMode) assertFixtureChildPathSafe(effectiveUserData, credentials);
  let session, identity, candidate;
  if (settings.resume) {
    // A token goes to the origin that issued it over HTTPS, so one round trip is enough; a re-pointed or plain-HTTP origin must prove its Core ID first.
    if (repointed || !address.startsWith("https:")) {
      identity = await request(address, "/api/client/identity");
      if (epoch !== loginEpoch) throw cancelled;
      if (identity.version !== 1 || !identity.coreId) throw new Error("Core 不支持客户端协议 v1");
      if (!old || old.coreId !== identity.coreId || identity.loginRequired !== true) throw Object.assign(new Error("Core 身份已变化，请重新登录"), { status: 409 });
    }
    if (!old) throw Object.assign(new Error("Core 身份已变化，请重新登录"), { status: 409 });
    if (
      hasExpectedResumeIdentity &&
      ((settings.expectedOrigin && old.origin !== settings.expectedOrigin) ||
        (settings.expectedCoreId && old.coreId !== settings.expectedCoreId) ||
        (settings.expectedSessionId && old.sessionId !== settings.expectedSessionId))
    ) {
      throw cancelled;
    }
    // If Daemon already rotated the token while GUI was closed, resume using Daemon's freshest token (R05).
    const daemonSnap = daemon?.sessionSnapshot?.();
    if (hasExpectedResumeIdentity && daemon) {
      const sameDaemonSession = daemonSnap?.state === "active"
        && daemonSnap.origin === (settings.expectedOrigin || address)
        && daemonSnap.coreId === (settings.expectedCoreId || old.coreId)
        && (!settings.expectedSessionId || daemonSnap.sessionId === settings.expectedSessionId);
      if (!sameDaemonSession) throw cancelled;
    }
    const canAdoptDaemonSnap = !repointed
      && daemonSnap?.state === "active"
      && daemonSnap.token
      && daemonSnap.origin === address
      && daemonSnap.coreId === old.coreId
      && (!settings.expectedSessionId || daemonSnap.sessionId === settings.expectedSessionId);
    const effective = canAdoptDaemonSnap
      ? { ...old, token: daemonSnap.token, sessionId: daemonSnap.sessionId || old.sessionId, expiresAt: daemonSnap.expiresAt || old.expiresAt }
      : old;
    session = await request(address, "/api/session", { token: effective.token });
    if (epoch !== loginEpoch) throw cancelled;
    if (settings.expectedCoreId && session.coreId !== settings.expectedCoreId) throw cancelled;
    if (settings.expectedSessionId && session.sessionId !== settings.expectedSessionId) throw cancelled;
    if (session.coreId !== effective.coreId || !session.authenticated) throw Object.assign(new Error("Core 身份或登录状态不匹配"), { status: 409 });
    candidate = effective;
  } else if (["sms", "browser", "choice"].includes(settings.method)) {
    const sms = settings.method === "sms", choosing = settings.method === "choice";
    const pending = choosing ? pendingChoice : sms ? pendingSms : pendingBrowser;
    if (choosing && (!pending || pending.expiresAt <= Date.now())) { clearChoice(); return { status: "expired" }; }
    if (!pending || pending.address !== address || (sms && pending.account !== String(settings.phone ?? "").trim())) throw new Error(sms ? "请先获取验证码" : "登录已结束，请重试");
    if (choosing) {
      const { transactionId, bindingToken, stepId } = pending;
      const { choice, email, password } = settings;
      if (choice !== "link" && choice !== "register") throw new Error("请选择登录方式");
      if (choice === "link" && (typeof email !== "string" || !email.trim() || typeof password !== "string" || !password)) throw new Error("请输入原账号邮箱和密码");
      try {
        session = await request(address, "/api/auth/respond", { transactionId, bindingToken, stepId, choice, ...(choice === "link" ? { email: email.trim(), password } : {}) });
      } catch (error) {
        if (epoch !== loginEpoch) throw cancelled;
        const raw = typeof error.message === "string" && error.message && error.message !== "无法连接 Core" ? error.message.trim() : "";
        if (error.status === 409 || error.status === 410 || error.status === 401) {
          clearChoice();
          const fallback = error.status === 409
            ? "此登录方式已绑定其他账号，请重新登录"
            : error.status === 410
              ? "验证已过期，请重新登录"
              : "登录事务无效或已过期，请重新登录";
          return { status: "ended", error: raw || fallback };
        }
        if (pending.expiresAt <= Date.now()) {
          clearChoice();
          return { status: "expired" };
        }
        if (choice === "link" && error.status === 400) {
          throw new Error(raw || "原邮箱或密码不正确，请重新输入");
        }
        throw error;
      }
    } else if (sms) {
      const code = String(settings.code ?? "");
      if (!/^[0-9]{6}$/.test(code)) throw new Error("请输入 6 位验证码");
      // A wrong code (401) may be retried on the same transaction; a new code means a new start.
      session = await request(address, "/api/auth/respond", { transactionId: pending.transactionId, bindingToken: pending.bindingToken, stepId: pending.stepId, code });
    } else {
      try { session = await awaitBrowserLogin(pending, epoch); }
      finally { if (pendingBrowser === pending) pendingBrowser = undefined; }
    }
    if (epoch !== loginEpoch) throw cancelled;
    // The browser can finish with either a workspace or a choice in the desktop window.
    if (settings.method === "browser") { if (tray?.isHidden()) tray.show(); else activateExistingWindow([window]); }
    if (!choosing && session.status === "choose_account") return beginChoice(pending, session);
    if (session.coreId !== pending.coreId) throw new Error("Core 身份在登录期间发生变化");
    if (!session.token || !session.sessionId) throw new Error("登录信息无效，请重新登录");
    clearChoice();
    candidate = { origin: address, account: pending.account, name: pending.name, token: session.token, coreId: session.coreId, sessionId: session.sessionId, expiresAt: session.expiresAt };
  } else {
    identity = await accountIdentity(address, "password", epoch);
    const transaction = await request(address, "/api/auth/start", { account: settings.email, name: settings.name, clientInstanceId: clientInstanceId() });
    session = await request(address, "/api/auth/respond", { ...transaction, password: settings.password });
    if (epoch !== loginEpoch) throw cancelled;
    if (session.coreId !== identity.coreId) throw new Error("Core 身份在登录期间发生变化");
    candidate = { origin: address, account: String(settings.email).trim().toLowerCase(), name: String(settings.name), token: session.token, coreId: session.coreId, sessionId: session.sessionId, expiresAt: session.expiresAt };
  }
  await applySignedInSession(candidate, { address, epoch, resume: Boolean(settings.resume), capturedCommandSeq, capturedVersion });
}
if (uninstallStopMode) {
  // Headless `--uninstall-stop` invoked by NSIS real uninstaller even when GUI is closed (R02 / S2.23 / S2.24 / S2.25 / S2.28).
  // Delegates strictly to `resolveClientInstallEntry({ uninstallStopMode: true })` so unused fresh installs exit 0
  // under the registry lock BEFORE `registerInstallProfile` or `verifyPackagedRuntimeBeforeImport` ever touch disk!
  void (async () => {
    try {
      const resourceRoot = app.isPackaged ? process.resourcesPath : path.join(root, "dist-personal");
      const installDir = path.dirname(process.execPath);
      const entry = resolveClientInstallEntry({
        uninstallStopMode: true,
        fixtureMode,
        isPackaged: app.isPackaged,
        installDir,
        profileDir: effectiveUserData,
        resourceRoot,
        version: app.getVersion(),
      });
      if (entry.action === "exit_clean_unused") {
        if (!fixtureMode && process.platform === "win32") {
          disableWindowsAutostart({
            profileArg: profile,
            fixtureMode,
            isPackaged: app.isPackaged,
          });
        }
        app.exit(0);
        return;
      }
      if (entry.action !== "run_uninstall_stop") {
        app.exit(1);
        return;
      }
      const { runtime, profiles } = entry;
      const mod = await import(pathToFileURL(runtime.daemonScript).href);
      const requireCodeSignature = resolveRequireCodeSignature({
        isPackaged: app.isPackaged,
        fixtureMode,
        manifestSigned: runtime.manifestSigned,
        winIpcHelper: runtime.winIpcHelper,
        exePath: process.execPath,
      });
      let allVerified = true;
      for (const dir of profiles) {
        const res = await runUninstallStopHeadless({
          daemonModule: mod,
          profileDir: dir,
          runtime,
          fixtureMode,
          requireCodeSignature,
        });
        if (!res?.verified) {
          allVerified = false;
        }
      }
      if (allVerified && !fixtureMode && process.platform === "win32") {
        disableWindowsAutostart({
          profileArg: profile,
          fixtureMode,
          isPackaged: app.isPackaged,
        });
      }
      app.exit(allVerified ? 0 : 1);
    } catch {
      app.exit(1);
    }
  })();
} else if (!app.requestSingleInstanceLock() || process.argv.includes("--quit")) quitApp();
else {
  app.on("second-instance", (_event, args) => {
    if (args.includes("--quit")) {
      // Non-interactive `--quit` (updates/shutdown) detaches GUI only without stopping background Daemon (§4.1).
      daemon?.detach();
      quitApp();
    } else if (!shuttingDown) {
      if (tray?.isHidden()) tray.show();
      else activateExistingWindow([window]);
    }
  });
  app.on("window-all-closed", () => { if (!stopAllInFlight && (quitting || !tray)) app.quit(); });
  // Windows WM_QUERYENDSESSION: non-interactive GUI-only graceful detach without prompting (§4.1).
  app.on("session-end", () => {
    cancelUpdateWait?.();
    clearSensitiveClipboard();
    daemon?.detach();
    quitting = true;
    app.quit();
  });
  app.on("before-quit", (event) => {
    cancelUpdateWait?.();
    clearSensitiveClipboard();
    quitting = true;
    resetFloat();
    try { if (window && !window.isDestroyed()) window.hide(); } catch { /* ignore */ }
    tray?.destroy();
    tray = undefined;
    ensureProcessExits(installing ? 4000 : 5000);
    if (daemon) {
      // GUI exit only detaches IPC; background Daemon & running Agent tasks keep running (Stage 2).
      daemon.detach();
      return;
    }
    if (shuttingDown || !device) return;
    event.preventDefault(); shuttingDown = true;
    let finished = false;
    const quitNow = () => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      if (installing && window && !window.isDestroyed()) {
        try { window.destroy(); } catch { /* ignore */ }
      }
      app.quit();
    };
    // Bound shutdown so a stalled network call in device.stop() never blocks updates or manual quit.
    const timer = setTimeout(() => {
      if (finished) return;
      finished = true;
      try { if (window && !window.isDestroyed()) window.destroy(); } catch { /* ignore */ }
      app.exit(0);
    }, 2500);
    if (!installing) timer.unref?.();
    void device.stop().finally(quitNow);
  });
  app.on("quit", () => {
    if (hardExitTimer) { clearTimeout(hardExitTimer); hardExitTimer = null; }
  });
  app.whenReady().then(async () => {
    mkdirSync(app.getPath("userData"), { recursive: true });
    if (!safeStorage.isEncryptionAvailable()) throw new Error("系统加密存储不可用");
    if (fixtureMode) {
      for (const child of [credentials, clientInstanceFile, path.join(effectiveUserData, "devices")]) {
        assertFixtureChildPathSafe(effectiveUserData, child);
      }
    }
    const resourceRoot = app.isPackaged ? process.resourcesPath : path.join(root, "dist-personal");
    const installDir = path.dirname(process.execPath);
    const uninstaller = path.join(installDir, `Uninstall ${path.basename(process.execPath)}`);
    const executorFile = path.join(resourceRoot, "client-executor", "client-node", "client-node.js");

    // Delegate normal GUI install-profile registration & packaged runtime verification to the single shared entry
    // dispatcher (`registerInstallProfile` runs strictly BEFORE `verifyPackagedRuntimeBeforeImport`, S2.24 / S2.25)!
    const guiEntry = resolveClientInstallEntry({
      uninstallStopMode: false,
      fixtureMode,
      isPackaged: app.isPackaged,
      installDir,
      profileDir: effectiveUserData,
      resourceRoot,
      version: app.getVersion(),
    });
    let resolvedDaemonRuntime = guiEntry.action === "start_gui" ? guiEntry.runtime : null;
    if (resolvedDaemonRuntime) {
      daemonModule = await import(pathToFileURL(resolvedDaemonRuntime.daemonScript).href);
    }
    if (process.platform === "win32" && daemonModule && resolvedDaemonRuntime?.winIpcHelper && existsSync(resolvedDaemonRuntime.winIpcHelper)) {
      dpapiCodec = daemonModule.createWindowsDpapiCodec(resolvedDaemonRuntime.winIpcHelper);
    }
    if (process.platform === "win32" && app.isPackaged && !fixtureMode && daemonModule && resolvedDaemonRuntime) {
      const bootRequireCodeSignature = resolveRequireCodeSignature({
        isPackaged: app.isPackaged,
        fixtureMode,
        manifestSigned: resolvedDaemonRuntime.manifestSigned,
        winIpcHelper: resolvedDaemonRuntime.winIpcHelper,
        exePath: process.execPath,
      });
      const handoff = await finalizeWindowsUpdateHandoffAfterBoot({
        daemonModule,
        installDir,
        profileDir: effectiveUserData,
        defaultProfileDir: productionUserData,
        candidateRuntime: resolvedDaemonRuntime,
        appVersion: app.getVersion(),
        guiExecutable: process.execPath,
        uninstallerExecutable: uninstaller,
        requireCodeSignature: bootRequireCodeSignature,
        fixtureMode: false,
      }).catch(() => null);
      if (handoff?.ok && handoff.status === "committed" && handoff.journal?.targetVersion === app.getVersion()) {
        completedVersion = app.getVersion();
      }
      // IPC authenticates the exact node.exe path, including a verified rollback for this profile.
      if (handoff?.rollbackRuntime) resolvedDaemonRuntime = handoff.rollbackRuntime;
    }

    const overrideOrigin = process.argv.find((a) => a.startsWith("--origin="))?.slice(9) ?? process.env.NEX_CORE_ORIGIN;
    const targetOrigin = overrideOrigin ? coreOrigin(overrideOrigin) : undefined;
    if (fixtureMode && targetOrigin && !isPrivateOrigin(targetOrigin)) {
      throw new Error("Fixture mode refused: --origin / NEX_CORE_ORIGIN must target a loopback or private-network Core");
    }
    const titleBarOverlay = { color: "#00000000", symbolColor: "#536174", height: 44 };
    window = new BrowserWindow({ width: 1240, height: 880, minWidth: 760, minHeight: 600, show: !backgroundUpgradeMode, title: "NexBot", icon: path.join(root, "electron", "client", "nexbot-icon.png"), autoHideMenuBar: true,
      ...(process.platform === "win32" ? { titleBarStyle: "hidden", titleBarOverlay } : {}),
      webPreferences: { preload: path.join(root, "electron", "nex-client-preload.cjs"), contextIsolation: true, sandbox: true, nodeIntegration: false, partition: `nex-client-${randomBytes(12).toString("hex")}` } });
    if (process.platform === "win32") {
      floating = createClientFloat({
        owner: window, getOrigin: floatOrigin, changed: () => { tray?.refresh(); void daemon?.syncProtectedIdentities().catch(() => {}); },
        showMain: () => tray?.show() || activateExistingWindow([window]),
        hideMain: () => {
          if (window.isDestroyed()) return;
          if (!tray?.hide(window)) window.minimize();
        },
        expired: (ver) => window.webContents.send("nex:auth-check-needed", ver && typeof ver === "object" ? ver : lastAuthoritativeSession),
      });
      const closeFloat = () => floating?.close();
      for (const event of ["show", "restore", "maximize", "enter-full-screen"]) window.on(event, closeFloat);
      window.once("closed", resetFloat);
      ipcMain.handle("client:open-float", async (event, key) => {
        validate(event);
        if (event.senderFrame.url === connectionPage || typeof key !== "string" || key.length > 1024) throw new Error("无法打开悬浮窗");
        if (!floatOrigin() && !(await ensureWorkspaceReadyForFloat())) throw new Error("无法打开悬浮窗");
        if (!floatOrigin()) throw new Error("无法打开悬浮窗");
        floating.open(key, { hideMain: true });
      });
      // Shell-owned chrome also works with older Core UI and the offline login page.
      const chromeCss = readFileSync(path.join(root, "electron", "client", "window-chrome.css"), "utf8");
      window.webContents.on("dom-ready", () => { void window.webContents.insertCSS(chromeCss).catch(() => {}); });
      ipcMain.on("client:chrome-theme", (event, dark) => {
        try { validate(event); } catch { return; }
        if (typeof dark !== "boolean") return;
        window.setTitleBarOverlay({ ...titleBarOverlay, symbolColor: dark ? "#dce5f1" : titleBarOverlay.symbolColor });
        floating.theme(dark);
      });
    }
    const processCreateTimes = new Map();
    const recordOwnCreateTime = (pid) => {
      if (!Number.isInteger(pid) || pid <= 1 || processCreateTimes.has(pid)) return;
      processCreateTimes.set(pid, null);
      if (process.platform === "win32") {
        const script = `$p = Get-CimInstance Win32_Process -Filter 'ProcessId=${pid}' -ErrorAction SilentlyContinue; if ($p -and $p.CreationDate) { $p.CreationDate.ToFileTimeUtc().ToString() }`;
        execFile("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], { windowsHide: true, timeout: 2500 }, (_err, stdout) => {
          const val = String(stdout ?? "").trim();
          if (/^\d{10,}$/.test(val)) processCreateTimes.set(pid, val);
        });
      } else {
        execFile("ps", ["-o", "lstart=", "-p", String(pid)], { timeout: 2500, env: { ...process.env, LC_ALL: "C", TZ: "UTC" } }, (_err, stdout) => {
          const val = String(stdout ?? "").trim().replace(/\s+/g, " ");
          if (val) processCreateTimes.set(pid, val);
        });
      }
    };
    recordOwnCreateTime(process.pid);
    const getProtectedIdentities = () => {
      const seen = new Set();
      const list = [];
      const add = (pid, label) => {
        if (!Number.isInteger(pid) || pid <= 1 || seen.has(pid)) return;
        seen.add(pid);
        recordOwnCreateTime(pid);
        const createTime = processCreateTimes.get(pid);
        list.push({
          pid,
          executablePath: process.execPath,
          bundleId: activeAppUserModelId,
          ...(createTime ? { processCreateTime: createTime } : {}),
          label,
        });
      };
      add(process.pid, "electron-main");
      try {
        for (const metric of app.getAppMetrics()) add(metric.pid, metric.type);
      } catch { /* ignore */ }
      // Register both canonical production AUMID and active fixture AUMID (P1.09).
      list.push({ executablePath: process.execPath, bundleId: "com.nexbot.client", label: "aumid-production" });
      if (activeAppUserModelId !== "com.nexbot.client") {
        list.push({ executablePath: process.execPath, bundleId: activeAppUserModelId, label: "aumid-active" });
      }
      return list;
    };
    let pendingRemoteUpgradeReq = null;
    let remoteUpgradeRunner = null;
    const queueRemoteUpgrade = (payload) => {
      if (!payload || typeof payload !== "object" || typeof payload.requestId !== "string") return;
      if (remoteUpgradeRunner) void remoteUpgradeRunner(payload);
      else pendingRemoteUpgradeReq = payload;
    };
    if (daemonModule && resolvedDaemonRuntime) {
      const runtime = resolvedDaemonRuntime;
      const requireCodeSignature = resolveRequireCodeSignature({
        isPackaged: app.isPackaged,
        fixtureMode,
        manifestSigned: runtime.manifestSigned,
        winIpcHelper: runtime.winIpcHelper,
        exePath: process.execPath,
      });
      daemon = new ClientDaemonController({
        daemonModule,
        profileDir: effectiveUserData,
        profileName,
        runtime,
        machineId: clientInstanceId(),
        appVersion: app.getVersion(),
        guiExecutable: process.execPath,
        uninstallerExecutable: uninstaller,
        fixtureMode,
        autoRelaunch: pendingAutoRelaunch,
        requireCodeSignature,
        safeStorage,
        getProtectedIdentities,
        onState: () => tray?.refresh(),
        onSessionChanged: (snap) => {
          // Serialize Cookie sync + monotonic version check BEFORE advancing version or notifying renderer (S2.34).
          // NEVER overwrite legacy `connection.bin` here; Daemon's `daemon/session.bin` is the sole atomic store (S2.17).
          void enqueueAuthoritativeSessionApply(snap, { broadcast: true }).catch(() => {
            // Cookie write failed: preserve previous `lastAuthoritativeSession` and skip broadcast so caller retries cleanly.
          });
        },
        onDeviceRevoked: () => tray?.refresh(),
        onRemoteUpgradeRequested: queueRemoteUpgrade,
      });
      // Run lossless Windows DPAPI migration first and DO NOT swallow migration errors (S2.31)!
      await daemon.ensureWindowsMigration();
      // Attach to Daemon FIRST; NEVER read legacy `connection.bin` on IPC attach failure or when `daemon/session.bin` exists (S2.17)!
      let daemonAttached = false;
      try {
        const connected = await daemon.ensureConnected({ spawnIfNeeded: !pendingAutoRelaunch, autoRelaunch: pendingAutoRelaunch });
        daemonAttached = Boolean(connected);
      } catch {
        daemonAttached = false;
      }
      if (daemonAttached) {
        let snap = daemon.sessionSnapshot();
        if (snap?.state === "stopped" && snap.hasPersistedSession && !pendingAutoRelaunch) {
          // Manual user reopen after `stopped_by_user`: let authoritative Daemon verify & resume its persisted `session.bin` (S2.17).
          const resumeOutcome = await attemptStoppedDaemonStartupResume(daemon, {
            interactive: true,
            autoRelaunch: false,
            expectedCommandSeq: daemon.state()?.commandSeq,
          });
          if (resumeOutcome.status === "resumed" && resumeOutcome.session) {
            snap = resumeOutcome.session;
            daemonResumePending = false;
            daemonResumeHint = undefined;
          } else if (resumeOutcome.status === "retryable") {
            daemonResumePending = Boolean(resumeOutcome.canRetry);
            daemonResumeHint = resumeOutcome.hint;
            connectionError = resumeOutcome.error || STOPPED_RESUME_NETWORK_ERROR;
          } else if (resumeOutcome.status === "invalidated") {
            daemonResumePending = false;
            daemonResumeHint = undefined;
            if (resumeOutcome.error) connectionError = resumeOutcome.error;
          }
        }
        if (snap?.state === "active" && snap.token && snap.origin && (!fixtureMode || isPrivateOrigin(snap.origin))) {
          saved = {
            ...saved,
            origin: snap.origin,
            name: snap.name || saved?.name || os.hostname() || "此电脑",
            token: snap.token,
            coreId: snap.coreId,
            sessionId: snap.sessionId,
            expiresAt: snap.expiresAt,
          };
          sessionApplier.setLastVersion({ loginGeneration: snap.loginGeneration ?? 0, tokenVersion: snap.tokenVersion ?? 0 }, "active");
          lastAuthoritativeSession = sessionApplier.getLastVersion();
        } else if (
          snap?.authoritativeSessionStatus === "missing" &&
          snap?.state !== "stopped" &&
          existsSync(credentials) &&
          (!fixtureMode || fixtureHadMarker)
        ) {
          // Legacy fallback ONLY when Daemon explicitly confirmed `daemon/session.bin` is ENOENT (never on unreadable/non-file, S2.17)!
          try {
            const candidate = readSavedCredentials();
            if (candidate && (!fixtureMode || isPrivateOrigin(candidate.origin))) {
              saved = candidate;
            }
          } catch { /* ignore unreadable legacy copy */ }
        }
      } else {
        connectionError = "无法连接到本地后台服务，请重试";
      }
    } else if (!app.isPackaged && existsSync(executorFile)) {
      if (existsSync(credentials) && (!fixtureMode || fixtureHadMarker)) {
        try {
          const candidate = readSavedCredentials();
          if (candidate && (!fixtureMode || isPrivateOrigin(candidate.origin))) saved = candidate;
        } catch { /* ignore */ }
      }
      const { createClientNode } = await import(pathToFileURL(executorFile).href);
      device = new ClientDevice({
        directory: path.join(app.getPath("userData"), "devices"),
        safeStorage,
        request,
        createNode: createClientNode,
        changed: () => tray?.refresh(),
        sessionRefreshed,
        machineId: clientInstanceId(),
        getProtectedIdentities,
        fixtureMode,
        profileName,
        powerHelper: fixtureMode ? false : { enabled: true },
      });
      if (!fixtureMode) {
        powerMonitor.on("resume", () => device?.notifySystemWake("electron_resume"));
      }
    }
    // An explicit `--origin` override re-points a saved login; resume still verifies Core ID before any token is sent.
    if (saved && targetOrigin && saved.origin !== targetOrigin) {
      saved = { ...saved, origin: targetOrigin }; repointed = true;
      if (!daemon) writeSavedCredentials(saved);
    }
    try {
      tray = createClientTray({
        Tray,
        Menu,
        nativeImage,
        iconPath: path.join(root, "electron", "client", "nexbot-icon.png"),
        getWindow: () => window,
        floatMenu: () => floating && floatOrigin() ? {
          open: floating.isOpen(),
          toggle: () => floating.isOpen()
            ? floating.close()
            : floating.open(undefined, { hideMain: window.isVisible() && (window.isFullScreen() || window.isMaximized()) }),
        } : undefined,
        onQuit: () => {
          quitRequest ??= requestUserQuit().finally(() => { quitRequest = undefined; });
        },
      });
    } catch {
      tray = undefined;
    }
    window.on("query-session-end", () => cancelUpdateWait?.());
    window.on("close", (event) => {
      cancelUpdateWait?.();
      if (quitting || shuttingDown || (installing && !waitingForUpdateIdle) || !tray) return;
      event.preventDefault();
      tray.hide(window);
    });
    window.on("show", () => tray?.windowShown(window));
    let activeRemoteUpgrade = null;
    // The NSIS uninstaller is present only after installation, including in a custom install directory.
    if (process.platform === "win32" && app.isPackaged && existsSync(uninstaller)) {
      updater = new ClientUpdater({
        version: app.getVersion(),
        directory: path.join(app.getPath("userData"), "updates"),
        changed: (state) => {
          if (!window?.isDestroyed()) window.webContents.send("nex:update-state", publicUpdateState(state));
          if (activeRemoteUpgrade && daemon) {
            if (state.status === "downloading") {
              const progress = typeof state.progress === "number" ? state.progress : 0;
              if (progress === 0 || progress === 1 || Math.abs(progress - activeRemoteUpgrade.lastProgress) >= 0.04) {
                activeRemoteUpgrade.lastProgress = progress;
                void daemon.reportUpgradeStatus({
                  requestId: activeRemoteUpgrade.requestId,
                  phase: "downloading",
                  previousVersion: app.getVersion(),
                  ...(state.version ? { targetVersion: state.version } : {}),
                  progress,
                });
              }
            }
          }
        },
      });
      updater.pruneDownloads();
      const checkBackground = (staleOnly = false) => {
        if (installing || shuttingDown) return;
        const target = origin ?? saved?.origin;
        if (!target) return;
        void (staleOnly ? updater.checkIfStale(target, { background: true, minIntervalMs: 10 * 60_000 }) : updater.check(target, { background: true }));
      };
      setInterval(() => checkBackground(false), 30 * 60_000).unref();
      window.on("focus", () => checkBackground(true));
      powerMonitor.on("resume", () => checkBackground(true));
    }

    const defaultInstall = process.platform === "win32" && app.isPackaged && !fixtureMode && !profile && effectiveUserData === productionUserData;
    const installProfile = { installDir, profileDir: effectiveUserData };
    // A local click and a remote upgrade share one handoff. Keep the original
    // request alive while a daemon-owned turn finishes without blocking new work.
    const prepareClientHandoff = (prepared, report) => {
      const epoch = loginEpoch;
      const login = daemon?.sessionSnapshot();
      let lastReport = Date.now();
      let cancelledWait = false;
      const endWait = () => {
        cancelUpdateWait = undefined;
        waitingForUpdateIdle = false;
        if (updater.status === "installing" && updater.waiting) updater.set("installing", { error: undefined });
      };
      return prepareWindowsUpdateHandoff({
        daemonModule,
        installDir,
        fallbackProfileDir: effectiveUserData,
        targetVersion: prepared.offer.version,
        currentVersion: app.getVersion(),
        runtime: resolvedDaemonRuntime,
        downloadedInstaller: prepared.file,
        currentExe: process.execPath,
        pid: process.pid,
        argv: process.argv,
        fixtureMode,
        requireCodeSignature: resolveRequireCodeSignature({
          isPackaged: app.isPackaged,
          fixtureMode,
          manifestSigned: resolvedDaemonRuntime.manifestSigned,
          winIpcHelper: resolvedDaemonRuntime.winIpcHelper,
          exePath: process.execPath,
        }),
        idleWait: {
          stillCurrent: () => {
            const current = daemon?.sessionSnapshot();
            return !cancelledWait && !quitting && !shuttingDown && installing && loginEpoch === epoch &&
              current?.state === login?.state && current?.loginGeneration === login?.loginGeneration &&
              current?.origin === login?.origin && updater.readyFile === prepared.file &&
              !!updater.readyOffer && updater.sameOffer(updater.readyOffer, prepared.offer);
          },
          verifyInstaller: async () => {
            // Keep a local wait cancellable through verification and draining.
            if (report) endWait();
            if (quitRequest) await quitRequest;
            if (await updater.matchesFile(prepared.file, prepared.offer)) return true;
            updater.clearReady();
            updater.set("error", { issue: "package", error: "更新文件已丢失或损坏，请重新检查更新", progress: undefined });
            return false;
          },
          beforeCommit: async () => { if (quitRequest) await quitRequest; },
          onCommitting: endWait,
          onWaiting: async () => {
            const firstWait = !waitingForUpdateIdle;
            waitingForUpdateIdle = true;
            if (firstWait && updater) {
              if (!report) cancelUpdateWait = () => {
                // Keep installing locked until prepareWindowsUpdateHandoff releases every drain gate.
                cancelledWait = true;
                cancelUpdateWait = undefined;
                if (!updater.restoreReady()) updater.set("error", { issue: "package" });
              };
              updater.set("installing", { waiting: true, canCancel: !report, error: undefined });
            }
            // Core expires silent remote upgrades. Refresh only the original request.
            if (!report || Date.now() - lastReport < 60_000) return;
            lastReport = Date.now();
            await report({ phase: "installing", targetVersion: prepared.offer.version, progress: 1 });
          },
        },
      }).then((result) => cancelledWait && result.status === "deferred"
        ? { ...result, cancelled: true } : result).finally(endWait);
    };
    remoteUpgradeRunner = async (req) => {
      const requestId = req.requestId;
      const report = async (status) => {
        await daemon?.reportUpgradeStatus({
          requestId,
          previousVersion: app.getVersion(),
          ...(req.targetVersion ? { targetVersion: req.targetVersion } : {}),
          ...status,
        });
      };
      const maybeExitHeadless = () => {
        if (backgroundUpgradeMode && !quitting && !shuttingDown) {
          setTimeout(() => {
            daemon?.detach();
            quitApp();
          }, 200);
        }
      };
      if (!updater) {
        await report({ phase: "failed", error: "当前安装方式不支持应用内更新" });
        maybeExitHeadless();
        return;
      }
      if (installing || activeRemoteUpgrade) {
        return;
      }
      const target = origin ?? saved?.origin ?? req.origin;
      if (!target) {
        await report({ phase: "failed", error: "设备尚未连接服务，无法检查更新" });
        maybeExitHeadless();
        return;
      }
      activeRemoteUpgrade = { requestId, lastProgress: -1 };
      try {
        await report({ phase: "checking" });
        const state = await updater.check(target, { background: false });
        if (state.status === "current") {
          await report({ phase: "succeeded", targetVersion: app.getVersion(), progress: 1 });
          maybeExitHeadless();
          return;
        }
        if (state.status !== "ready") {
          await report({ phase: "failed", error: state.error || "下载更新失败" });
          maybeExitHeadless();
          return;
        }
        installing = true;
        await report({ phase: "installing", ...(state.version ? { targetVersion: state.version } : {}), progress: 1 });
        const prepared = await updater.prepareInstall(target);
        if (prepared.action === "current") {
          installing = false;
          await report({ phase: "succeeded", targetVersion: app.getVersion(), progress: 1 });
          maybeExitHeadless();
          return;
        }
        if (prepared.action !== "install") {
          installing = false;
          await report({ phase: "failed", error: "更新包正在刷新，请稍后重试" });
          maybeExitHeadless();
          return;
        }
        if (req.confirmDefaultProfileFor) {
          // The daemon consumed a one-shot confirmation for the previous failed
          // request. Recheck the active login, package and profile before handoff.
          const confirm = () => {
            const snap = daemon?.sessionSnapshot();
            return defaultInstall && !!daemonModule && !!resolvedDaemonRuntime && !shuttingDown && !quitting
              && snap?.state === "active" && snap.origin === req.origin && snap.expiresAt > Date.now()
              && snap.loginGeneration === req.repairLoginGeneration && prepared.offer?.version === req.targetVersion;
          };
          if (!confirm() || !await repairDefaultInstallProfile({ ...installProfile, confirm })) {
            throw new Error("安装登记或更新状态已变化，请刷新后重试");
          }
          if (!await updater.matchesFile(prepared.file, prepared.offer)) {
            updater.clearReady();
            throw new Error("更新文件已丢失或损坏，请重新检查更新");
          }
        }
        if (daemonModule && resolvedDaemonRuntime) {
          const handoff = await prepareClientHandoff(prepared, report);
          if (!handoff.ok) {
            installing = false;
            const missing = handoff.error === "registry_missing_on_used_install";
            const repairable = missing && defaultInstall && canRepairDefaultInstallProfile(installProfile);
            const message = missing ? "安装登记不完整，请在本机确认数据目录后更新" : handoff.error || "更新已延后";
            updater.restoreReady(message, handoffIssue(handoff.reason));
            await report({
              phase: "failed", error: repairable ? handoff.error : message,
              ...(repairable ? { canRepairDefaultProfile: true, targetVersion: prepared.offer.version } : {}),
            });
            maybeExitHeadless();
            return;
          }
        } else {
          const launchArgs = buildUpdateRelaunchArgs(process.argv);
          await runInstallerAfterExit({ downloaded: prepared.file, currentExe: process.execPath, pid: process.pid, args: launchArgs });
        }
        await report({ phase: "restarting", ...(prepared.offer?.version ? { targetVersion: prepared.offer.version } : {}), progress: 1 });
        await new Promise((resolve) => setTimeout(resolve, 250));
        setTimeout(() => quitApp(), 50);
      } catch (error) {
        installing = false;
        const message = error instanceof Error && error.message ? error.message : "后台升级失败";
        if (updater?.status === "installing") updater.restoreReady(message);
        await report({ phase: "failed", error: message });
        maybeExitHeadless();
      } finally {
        activeRemoteUpgrade = null;
      }
    };
    if (pendingRemoteUpgradeReq) {
      const queued = pendingRemoteUpgradeReq;
      pendingRemoteUpgradeReq = null;
      void remoteUpgradeRunner(queued);
    }
    const bundledUi = path.join(resourceRoot, "client-ui");
    const handleLocalMedia = (req) => {
      if ((req.method !== "GET" && req.method !== "HEAD") || !origin) return null;
      let parsed;
      try { parsed = new URL(req.url); } catch { return null; }
      if (parsed.origin !== origin || !parsed.pathname.startsWith(LOCAL_MEDIA_PREFIX)) return null;
      const entry = localMediaTokens.get(parsed.pathname.slice(LOCAL_MEDIA_PREFIX.length));
      if (!entry) return new Response("Not found", { status: 404 });
      return localMediaResponse(req, entry);
    };
    ipcMain.on("client:cancel-cli-request", (event, id) => {
      if (!origin || !event.senderFrame || event.senderFrame.url === connectionPage) return;
      if (!floating?.accepts(event)) {
        try { validate(event); } catch { return; }
      }
      cancelCliRequest(id, origin);
    });
    const installedLocalUi = installLocalUi(window.webContents.session, existsSync(bundledUi) ? bundledUi : path.join(root, "ui"), () => origin, handleLocalMedia);
    if (!installedLocalUi) {
      const protocolHandler = (req) => handleLocalMedia(req) ?? forwardSessionRequest(window.webContents.session, req, () => origin);
      window.webContents.session.protocol.handle("https", protocolHandler);
      window.webContents.session.protocol.handle("http", protocolHandler);
    }
    installClipboardImagePaste(window.webContents, clipboard, () => origin);
    window.webContents.on("context-menu", (_event, params) => {
      if (!params.isEditable && !params.linkURL && !params.selectionText) return;
      const items = [];
      if (params.linkURL) {
        items.push({ label: "复制链接", click: () => clipboard.writeText(params.linkURL) });
      }
      if (params.isEditable) {
        if (items.length) items.push({ type: "separator" });
        items.push(
          { label: "撤销", role: "undo", enabled: params.editFlags.canUndo },
          { label: "重做", role: "redo", enabled: params.editFlags.canRedo },
          { type: "separator" },
          { label: "剪切", role: "cut", enabled: params.editFlags.canCut },
          { label: "复制", role: "copy", enabled: params.editFlags.canCopy },
          { label: "粘贴", role: "paste", enabled: params.editFlags.canPaste },
          { type: "separator" },
          { label: "全选", role: "selectAll", enabled: params.editFlags.canSelectAll },
        );
      } else if (params.selectionText) {
        if (items.length) items.push({ type: "separator" });
        items.push({ label: "复制", role: "copy", enabled: params.editFlags.canCopy });
      }
      if (!items.length) return;
      Menu.buildFromTemplate(items).popup({ window, frame: params.frame });
    });
    window.webContents.setWindowOpenHandler(() => ({ action: "deny" }));
    window.webContents.on("will-attach-webview", (event) => event.preventDefault());
    window.webContents.on("will-navigate", (event, url) => { if (url !== connectionPage && (!origin || new URL(url).origin !== origin)) event.preventDefault(); });
    const permissionAllowed = (contents, permission, requesting, details) => !!saved && (contents === window.webContents || Boolean(floating?.owns(contents)))
      && ((trustedMicrophoneAllowed(permission, contents.getURL(), origin, details)
          && trustedMicrophoneAllowed(permission, requesting, origin, details))
        || (remoteClipboardWriteAllowed(permission, contents.getURL(), origin, details)
          && remoteClipboardWriteAllowed(permission, requesting, origin, details)));
    window.webContents.session.setPermissionRequestHandler((contents, permission, callback, details) =>
      callback(permissionAllowed(contents, permission, details.requestingUrl, details)));
    window.webContents.session.setPermissionCheckHandler((contents, permission, requesting, details) =>
      permissionAllowed(contents, permission, requesting, details));
    ipcMain.handle("client:connection", (event) => {
      validate(event, true);
      if (registrationResume.isSuperseded()) {
        clearPendingRegistrationResume({ clearError: true });
      }
      const pendingReg = registrationResume.get();
      const daemonSnap = daemon?.sessionSnapshot?.();
      const canRetry = Boolean(
        saved ||
        (daemonResumePending && (!daemonSnap || (daemonSnap.state === "stopped" && daemonSnap.hasPersistedSession) || daemonSnap.state === "active")),
      );
      return {
        origin: saved?.origin ?? daemonResumeHint?.origin ?? targetOrigin ?? defaultOrigin,
        name: saved?.name ?? daemonResumeHint?.name ?? os.hostname() ?? "我的电脑",
        saved: !!saved,
        canRetry,
        resuming,
        error: connectionError,
        ...(pendingReg ? { registrationResumeId: pendingReg.id } : {}),
      };
    });
    ipcMain.handle("client:list-models", async (event, settings) => {
      validate(event);
      if (!saved || !origin || event.senderFrame?.url === connectionPage) throw new Error("请先登录");
      return fetchModelCatalog(settings);
    });
    const requireDevice = (event) => { validate(event); if (!saved || !origin || (!daemon && !device)) throw new Error("请先登录并安装完整客户端"); return daemon ?? device; };
    ipcMain.handle("client:device-state", (event) => { validate(event); return saved && origin && (daemon || device) ? (daemon ?? device).state() : { available: false }; });
    ipcMain.handle("client:save-transcript-pdf", async (event) => {
      validate(event);
      const bytes = await event.sender.printToPDF({ pageSize: "A4", displayHeaderFooter: false });
      validate(event);
      const result = await dialog.showSaveDialog(window, {
        defaultPath: "聊天记录.pdf", filters: [{ name: "PDF", extensions: ["pdf"] }],
      });
      if (result.canceled || !result.filePath) return false;
      await writeFile(result.filePath, bytes);
      return true;
    });
    ipcMain.handle("client:cli-agents-enabled", async (event, enabled) => {
      const target = requireDevice(event);
      if (typeof enabled !== "boolean") throw new Error("无效的设备状态");
      return target.setCliAgentsEnabled(enabled);
    });
    ipcMain.handle("client:computer-enabled", async (event, enabled) => {
      const target = requireDevice(event);
      if (typeof enabled !== "boolean") throw new Error("无效的设备状态");
      return target.setComputerEnabled(enabled);
    });
    ipcMain.handle("client:device-reconcile", async (event, id, version) => {
      const target = requireDevice(event), epoch = loginEpoch;
      const result = await dialog.showMessageBox(window, { type: "question", title: "核实执行结果", message: "已确认这项操作停止？", detail: "确认后只清除未决状态，不会重新执行。", buttons: ["取消", "已确认停止"], defaultId: 0, cancelId: 0 });
      if (result.response !== 1) return target.state();
      if (epoch !== loginEpoch) throw new Error("登录已变化");
      return target.reconcile(String(id), Number(version));
    });
    ipcMain.handle("client:device-stop", async (event) => {
      validate(event);
      cancelUpdateWait?.();
      return logoutCoordinator.handleDeviceStop();
    });
    ipcMain.handle("client:cancel-resume", (event) => { validate(event, true); loginEpoch++; resetFloat(); clearPendingRegistrationResume({ clearError: true }); resuming = false; if (!daemon) void device?.stop(); });
    ipcMain.handle("client:connect", async (event, settings) => {
      validate(event, true); loginEpoch++; resetFloat(); resuming = !!settings.resume;
      if (settings.method !== "choice") clearChoice();
      if (!settings.resume) {
        clearPendingRegistrationResume();
      }
      const resolution = settings.resume
        ? registrationResume.resolveManualResume(settings.registrationResumeId)
        : { mode: "normal" };
      if (resolution.mode === "cancelled") {
        clearPendingRegistrationResume({ clearError: true });
        resuming = false;
        return { status: "resume_cancelled" };
      }
      const nextSettings = resolution.mode === "registration"
        ? {
          ...settings,
          expectedOrigin: resolution.expected.origin,
          expectedCoreId: resolution.expected.coreId,
          expectedSessionId: resolution.expected.sessionId,
        }
        : settings;
      try {
        return await login(nextSettings);
      } catch (error) {
        resuming = false;
        if (
          resolution.mode === "registration" &&
          (error?.cancelled ||
            registrationResume.get()?.id !== resolution.expected.id ||
            registrationResume.isSuperseded(resolution.expected))
        ) {
          clearPendingRegistrationResume({ clearError: true });
          return { status: "resume_cancelled" };
        }
        if (!error.cancelled) connectionError = error.message;
        throw error;
      }
    });
    ipcMain.handle("client:login-methods", async (event, value) => {
      validate(event, true);
      try { return shownLoginMethods(await request(coreOrigin(value || defaultOrigin), "/api/client/identity")); } catch { return ["password"]; }
    });
    // Email entry branching (`continue`), verification code resend (`code`), and email registration (`create`, with autoLogin).
    ipcMain.handle("client:registration", async (event, action, fields) => {
      validate(event, true);
      if (!["continue", "code", "create"].includes(action) || typeof fields?.email !== "string") {
        throw new Error("请检查填写的信息");
      }
      const email = fields.email.trim();
      if (!email || email.length > 254) throw new Error("请输入有效的邮箱地址");
      const address = coreOrigin((typeof fields.origin === "string" && fields.origin.trim()) || saved?.origin || targetOrigin || defaultOrigin);
      if (fixtureMode && !isPrivateOrigin(address)) throw new Error("Fixture mode only allows loopback or private-network Core origins");

      if (action === "continue") {
        const epoch = loginEpoch;
        await accountIdentity(address, "password", epoch);
        try {
          const result = await request(address, "/api/auth/email/continue", { email });
          if (epoch !== loginEpoch) throw cancelled;
          const resolvedEmail = typeof result?.email === "string" && result.email ? result.email : email.toLowerCase();
          if (result?.status === "register") {
            const resend = Number(result.resendAfterSeconds);
            return {
              status: "register",
              email: resolvedEmail,
              resendAfterSeconds: Number.isFinite(resend) && resend >= 0 ? Math.min(resend, 3600) : 60,
            };
          }
          if (result?.status === "login") return { status: "login", email: resolvedEmail };
          throw new Error("请稍后重试");
        } catch (error) {
          if (epoch !== loginEpoch) throw cancelled;
          if (error.status === 404) return { status: "login", email: email.toLowerCase() };
          throw error;
        }
      }

      if (action === "code") {
        const epoch = loginEpoch;
        await accountIdentity(address, "password", epoch);
        const result = await request(address, "/api/auth/register/code", { email });
        if (epoch !== loginEpoch) throw cancelled;
        if (result?.status !== "accepted") throw new Error("验证码发送失败，请重试");
        return { status: "accepted" };
      }

      if (!["code", "password", "passwordConfirm"].every((key) => typeof fields[key] === "string")) {
        throw new Error("请检查填写的注册信息");
      }
      if (fields.password !== fields.passwordConfirm) {
        throw new Error("两次输入的密码不一致");
      }
      cancelUpdateWait?.();
      const epoch = ++loginEpoch;
      resetFloat();
      clearPendingRegistrationResume();
      resuming = false;
      clearChoice();
      logoutCoordinator.clearVerifiedLogout();
      if (!daemon) await device?.stop();
      if (epoch !== loginEpoch) throw cancelled;
      const capturedCommandSeq = daemon ? daemon.readCurrentCommandSeq() : undefined;
      const capturedVersion = { ...lastAuthoritativeSession };
      if (fixtureMode) assertFixtureChildPathSafe(effectiveUserData, credentials);
      const identity = await accountIdentity(address, "password", epoch);
      const deviceName = String(typeof fields.name === "string" && fields.name.trim() ? fields.name.trim() : (saved?.name || os.hostname() || "我的电脑"));
      const data = {
        email,
        code: fields.code.trim(),
        password: fields.password,
        passwordConfirm: fields.passwordConfirm,
        autoLogin: true,
        name: deviceName,
        clientInstanceId: clientInstanceId(),
      };
      const result = await request(address, "/api/auth/register", data);
      if (epoch !== loginEpoch) throw cancelled;
      if (result?.status !== "registered") throw new Error("注册暂时不可用，请稍后重试");
      if (typeof result.token === "string" && result.token && typeof result.sessionId === "string" && result.sessionId) {
        if (result.coreId && result.coreId !== identity.coreId) throw new Error("Core 身份在登录期间发生变化");
        const candidate = {
          origin: address,
          account: email.toLowerCase(),
          name: deviceName,
          token: result.token,
          coreId: result.coreId || identity.coreId,
          sessionId: result.sessionId,
          expiresAt: result.expiresAt,
        };
        let committedSession;
        try {
          await applySignedInSession(candidate, {
            address,
            epoch,
            resume: false,
            capturedCommandSeq,
            capturedVersion,
            onCommitted: (next) => { committedSession = next; },
          });
          return { status: "registered", loggedIn: true };
        } catch (error) {
          if (error?.cancelled || epoch !== loginEpoch) throw cancelled;
          if (!committedSession) {
            // Local Daemon/storage never committed this session: revoke the unused Core token and fall back to Step 2a.
            void request(address, "/api/auth/logout", {}, candidate.token).catch(() => {});
            return { status: "registered", autoLoginFailed: true };
          }
          // Verify epoch and authoritative Daemon identity BEFORE writing `saved` so a superseded registration
          // never overwrites a newer login or recovers another account's session.
          if (daemon) {
            const snap = daemon.sessionSnapshot?.();
            const sameActiveSession = snap?.state === "active"
              && snap.origin === committedSession.origin
              && snap.coreId === committedSession.coreId
              && snap.sessionId === committedSession.sessionId;
            if (!sameActiveSession) throw cancelled;
            committedSession = {
              ...committedSession,
              token: snap.token || committedSession.token,
              expiresAt: snap.expiresAt || committedSession.expiresAt,
            };
          } else if (
            saved &&
            (saved.origin !== committedSession.origin ||
              saved.coreId !== committedSession.coreId ||
              saved.sessionId !== committedSession.sessionId)
          ) {
            throw cancelled;
          }
          if (epoch !== loginEpoch) throw cancelled;
          saved = committedSession;
          try {
            await login({
              resume: true,
              expectedOrigin: committedSession.origin,
              expectedCoreId: committedSession.coreId,
              expectedSessionId: committedSession.sessionId,
            });
            return { status: "registered", loggedIn: true };
          } catch (resumeError) {
            if (resumeError?.cancelled || epoch !== loginEpoch) {
              clearPendingRegistrationResume({ clearError: true });
              throw cancelled;
            }
            const armed = registrationResume.arm({
              origin: committedSession.origin,
              coreId: committedSession.coreId,
              sessionId: committedSession.sessionId,
            });
            if (!armed) {
              clearPendingRegistrationResume({ clearError: true });
              throw cancelled;
            }
            const detail = resumeError instanceof Error && resumeError.message
              ? resumeError.message
              : (error instanceof Error && error.message ? error.message : "账号已创建，但恢复工作台失败，请点击重新连接");
            connectionError = detail;
            return { status: "registered", resumePending: true, resumeId: armed.id, error: detail };
          }
        }
      }
      return { status: "registered", autoLoginFailed: true };
    });
    // Unlock the floating window only after the main window confirms the active session is past Step 4 nickname onboarding.
    ipcMain.handle("client:workspace-ready", async (event) => {
      validate(event);
      if (event.senderFrame?.url === connectionPage || !saved || !origin) return { ready: false };
      const ready = await ensureWorkspaceReadyForFloat();
      return { ready };
    });
    // Texts a login code or opens the system browser; client:connect then finishes the sign-in with the same method.
    ipcMain.handle("client:login-start", async (event, settings) => {
      validate(event, true);
      const epoch = loginEpoch, method = settings?.method, provider = settings?.provider;
      if (method !== "sms" && !(method === "browser" && (provider === "google" || provider === "apple"))) throw new Error("无效的登录方式");
      const phone = method === "sms" ? String(settings.phone ?? "").trim() : undefined;
      if (method === "sms" && (!phone || phone.length > 32)) throw new Error("请输入有效的手机号");
      // A code already sent stays usable until a new one is sent, as on the web; a browser sign-in is replaced at once.
      clearChoice();
      if (method === "browser") pendingBrowser = undefined;
      const address = coreOrigin(settings.origin || defaultOrigin);
      if (fixtureMode && !isPrivateOrigin(address)) {
        throw new Error("Fixture mode only allows loopback or private-network Core origins");
      }
      const identity = await accountIdentity(address, method === "sms" ? "sms" : `browser:${provider}`, epoch);
      const started = await request(address, "/api/auth/start", { method, ...(method === "sms" ? { account: phone } : { provider }), name: settings.name, clientInstanceId: clientInstanceId() });
      if (epoch !== loginEpoch) throw cancelled;
      const pending = { address, coreId: identity.coreId, name: String(settings.name), provider: method === "sms" ? "phone" : provider, transactionId: started.transactionId, bindingToken: started.bindingToken };
      if (method === "sms") {
        pendingSms = { ...pending, account: phone, stepId: started.stepId };
        const resend = Number(started.resendAfterSeconds);
        return { resendAfterSeconds: Number.isFinite(resend) && resend >= 0 ? Math.min(resend, 3600) : 60 };
      }
      const url = webUrl(started.authorizeUrl);
      if (!url) throw new Error("登录地址无效，请重试");
      pendingBrowser = { ...pending, expiresAt: started.expiresAt, pollIntervalSeconds: started.pollIntervalSeconds };
      const opened = await shell.openExternal(url).then(() => true, () => false);
      return { url, opened };
    });
    ipcMain.handle("client:cancel-login", (event) => { validate(event, true); loginEpoch++; pendingBrowser = undefined; clearChoice(); clearPendingRegistrationResume({ clearError: true }); });
    ipcMain.handle("client:check-session-auth", async (event, context) => {
      validate(event);
      if (!daemon) return { action: "invalidated", reason: "no_daemon" };
      const res = await daemon.checkSessionAuth(context && typeof context === "object" ? context : lastAuthoritativeSession);
      if ((res?.action === "use_newer_token" || res?.action === "valid") && res.session?.token && res.session?.origin) {
        if (!fixtureMode || isPrivateOrigin(res.session.origin)) {
          try {
            await enqueueAuthoritativeSessionApply(res.session, { broadcast: false });
          } catch {
            return { action: "network_error", reason: "cookie_sync_failed" };
          }
        }
        return {
          action: res.action,
          session: {
            loginGeneration: lastAuthoritativeSession.loginGeneration,
            tokenVersion: lastAuthoritativeSession.tokenVersion,
            state: res.session.state,
          },
        };
      }
      return { action: res?.action ?? "invalidated", reason: res?.reason };
    });
    ipcMain.handle("client:remember-login", async (event, loginSession) => {
      validate(event);
      if (!saved || !loginSession || loginSession.coreId !== saved.coreId || !/^[A-Za-z0-9_-]{43}$/.test(loginSession.token)) throw new Error("Invalid login session");
      cancelUpdateWait?.();
      const epoch = ++loginEpoch;
      logoutCoordinator.clearVerifiedLogout();
      const capturedCommandSeq = daemon ? daemon.readCurrentCommandSeq() : undefined;
      const capturedVersion = { ...lastAuthoritativeSession };
      pendingAutoRelaunch = false;
      clearPendingRegistrationResume();
      resetFloat();
      const verified = await request(origin, "/api/session", { token: loginSession.token });
      if (epoch !== loginEpoch || !saved) throw cancelled;
      if (!verified.authenticated || verified.coreId !== saved.coreId || verified.sessionId !== loginSession.sessionId) throw new Error("登录已失效，请重新连接");
      if (!daemon) await device?.stop();
      if (epoch !== loginEpoch || !saved) throw cancelled;
      const candidate = { ...saved, account: undefined, token: loginSession.token, sessionId: verified.sessionId, expiresAt: verified.expiresAt };
      if (daemon) {
        const res = await daemon.setSession(candidate, {
          interactive: true,
          isNewLogin: true,
          autoRelaunch: false,
          loginGeneration: capturedVersion.loginGeneration,
          tokenVersion: capturedVersion.tokenVersion,
          ...(typeof capturedCommandSeq === "number" ? { expectedCommandSeq: capturedCommandSeq } : {}),
        });
        if (
          !res ||
          res.accepted !== true ||
          res.session?.state !== "active" ||
          res.session.origin !== candidate.origin ||
          res.session.coreId !== candidate.coreId ||
          res.session.sessionId !== candidate.sessionId
        ) {
          throw new Error("后台会话状态已更新，请重试");
        }
        localMediaTokens.clear();
        const applied = await enqueueAuthoritativeSessionApply(res.session, {
          broadcast: false,
          expectedIdentity: { origin: candidate.origin, coreId: candidate.coreId, sessionId: candidate.sessionId },
        });
        if (!applied?.applied) throw new Error("后台会话状态已更新，请重试");
      } else {
        localMediaTokens.clear();
        saved = candidate;
        writeSavedCredentials(saved);
        await device?.start(saved);
      }
      if (epoch === loginEpoch) { resetFloat(); }
    });
    ipcMain.handle("client:forget-login", async (event) => {
      // Final authoritative guard BEFORE clearing login or stopping Daemon (S2.09 / R05 / R6.02):
      // Completes cleanly after a verified explicit `client:device-stop` for THIS exact login, while still
      // guarding against concurrent Account B takeover or 401 token-rotation races!
      validate(event);
      cancelUpdateWait?.();
      return logoutCoordinator.handleForgetLogin();
    });
    ipcMain.handle("client:disconnect", async (event) => {
      validate(event);
      cancelUpdateWait?.();
      return logoutCoordinator.handleDisconnect();
    });
    ipcMain.handle("client:external", async (event, value) => { validate(event); const url = webUrl(value); if (!url) throw new Error("Invalid URL"); await shell.openExternal(url); });
    ipcMain.handle("client:focus-window", (event) => {
      validate(event);
      if (shuttingDown || !window || window.isDestroyed()) return;
      if (tray?.isHidden()) tray.show();
      else activateExistingWindow([window]);
    });
    ipcMain.handle("client:open-path", async (event, value) => {
      validate(event);
      const file = await localFileTarget(value);
      if (file.error) return { ok: false, error: file.error };
      const failure = await shell.openPath(file.path);
      return failure ? { ok: false, error: "无法打开这个文件" } : { ok: true };
    });
    ipcMain.handle("client:reveal-path", async (event, value) => {
      validate(event);
      const file = await localFileTarget(value, { reveal: true });
      if (file.error) return { ok: false, error: file.error };
      shell.showItemInFolder(file.path);
      return { ok: true };
    });
    ipcMain.handle("client:local-media-url", async (event, value) => {
      validate(event);
      if (!origin) return { ok: false, error: "请先连接服务" };
      const file = await localMediaTarget(value);
      if (file.error) return { ok: false, error: file.error };
      const token = randomBytes(24).toString("base64url");
      localMediaTokens.set(token, file);
      while (localMediaTokens.size > 24) {
        const oldest = localMediaTokens.keys().next().value;
        if (oldest !== undefined) localMediaTokens.delete(oldest);
      }
      return { ok: true, url: `${origin}${LOCAL_MEDIA_PREFIX}${token}` };
    });
    ipcMain.handle("client:copy-sensitive", (event, value) => {
      if (!floating?.accepts(event)) validate(event);
      if (typeof value !== "string" || value.length > 65_536) throw new Error("无效的复制内容");
      clipboard.writeText(value);
      sensitiveClipboardValue = value;
      if (sensitiveClipboardTimer) clearTimeout(sensitiveClipboardTimer);
      sensitiveClipboardTimer = setTimeout(() => { clearSensitiveClipboard(); }, 30_000);
      sensitiveClipboardTimer.unref?.();
    });
    ipcMain.handle("client:link-context-menu", (event, target) => {
      if (!floating?.accepts(event)) validate(event);
      if (typeof target !== "string" || !target.trim() || target.length > 8192) return;
      const targetWindow = BrowserWindow.fromWebContents(event.sender) ?? window;
      Menu.buildFromTemplate([
        { label: "复制链接", click: () => clipboard.writeText(target) },
      ]).popup({ window: targetWindow, frame: event.senderFrame ?? undefined });
    });
    ipcMain.handle("client:copy-image", (event, payload) => {
      if (!floating?.accepts(event)) validate(event);
      const base64 = typeof payload?.base64 === "string" ? payload.base64 : "";
      if (!base64 || base64.length > 28 * 1024 * 1024) throw new Error("图片无效或过大");
      const bytes = Buffer.from(base64, "base64");
      if (!bytes.length || bytes.length > 20 * 1024 * 1024) throw new Error("图片无效或过大");
      const image = nativeImage.createFromBuffer(bytes);
      if (image.isEmpty()) throw new Error("无法解析图片内容");
      clipboard.writeImage(image);
      return true;
    });
    ipcMain.handle("client:content-protection", (event, on) => {
      if (!floating?.accepts(event)) validate(event);
      if (typeof on !== "boolean") throw new Error("无效的保护状态");
      BrowserWindow.fromWebContents(event.sender)?.setContentProtection(on);
    });
    ipcMain.handle("client:quit", (event) => { validate(event); cancelUpdateWait?.(); setTimeout(() => quitApp(), 50); });
    const unsupportedUpdate = () => ({ status: "unsupported", current: app.isPackaged ? app.getVersion() : "开发版" });
    ipcMain.handle("client:update-state", (event) => {
      validate(event);
      return updater ? { ...publicUpdateState(updater.state()), completedVersion } : unsupportedUpdate();
    });
    ipcMain.handle("client:update-cancel-wait", (event) => { validate(event); cancelUpdateWait?.(); });
    let verifyingHistory = false;
    const refreshBlockedUpdate = async (stillCurrent) => {
      // Rechecks are read-only, including the full recheck after explicit recovery.
      const inspection = await daemonModule.inspectInstallProfilesForHandoff({
        listProfilesStrict: () => listInstallProfilesStrict({ installDir, fallbackProfileDir: effectiveUserData }),
        platform: process.platform,
      }).catch(() => ({ canProceed: false, reason: "profile_lock_unverified" }));
      if (stillCurrent() && !updater.restoreReady(undefined, inspection.canProceed ? undefined : handoffIssue(inspection.reason))) {
        updater.set("error", { issue: "package", progress: undefined });
      }
    };
    ipcMain.handle("client:update-recheck", async (event) => {
      validate(event);
      if (!updater || !daemonModule || installing || activeRemoteUpgrade || updater.busy || !updater.issue) return;
      const offer = updater.readyOffer;
      const issue = updater.issue;
      await refreshBlockedUpdate(() => !installing && !activeRemoteUpgrade && !updater.busy &&
        updater.readyOffer === offer && updater.issue === issue);
    });
    ipcMain.handle("client:update-verify-history", async (event) => {
      validate(event);
      if (process.platform !== "win32" || verifyingHistory || !daemonModule?.recoverRevokedHistory || !updater?.readyOffer) return false;
      const offer = updater.readyOffer, epoch = loginEpoch;
      const stillCurrent = () => !installing && !activeRemoteUpgrade && !updater.busy &&
        updater.status === "ready" && updater.readyOffer === offer && updater.issue === "scope" &&
        epoch === loginEpoch && !window?.isDestroyed() && window?.webContents === event.sender &&
        event.senderFrame === window.webContents.mainFrame;
      if (!stillCurrent()) return false;
      verifyingHistory = true;
      try {
        const answer = await dialog.showMessageBox(window, {
          type: "question", message: "核验已撤销连接的旧记录？",
          detail: "请先等任务结束并重启 Windows。核验通过后仅标记旧连接已停止，不会关闭任务或删除会话。",
          buttons: ["取消", "核验旧记录"], defaultId: 0, cancelId: 0,
        });
        if (answer.response !== 1 || !stillCurrent()) return false;
        const verified = await daemonModule.recoverRevokedHistory({
          currentProfile: effectiveUserData, stillCurrent,
          listProfilesStrict: () => listInstallProfilesStrict({ installDir, fallbackProfileDir: effectiveUserData }),
        });
        if (!stillCurrent()) return false;
        await refreshBlockedUpdate(stillCurrent);
        return verified;
      } finally { verifyingHistory = false; }
    });
    ipcMain.handle("client:update-check", (event) => {
      validate(event);
      if (!updater) return unsupportedUpdate();
      if (installing || activeRemoteUpgrade) return publicUpdateState(updater.state());
      const target = origin ?? saved?.origin;
      if (!target) throw new Error("请先连接服务");
      return updater.check(target, { background: false }).then(publicUpdateState);
    });
    ipcMain.handle("client:update-install", async (event) => {
      validate(event);
      if (!updater) throw new Error("更新尚未就绪");
      if (installing || activeRemoteUpgrade) return;
      installing = true;
      const target = origin ?? saved?.origin;
      let prepared;
      try {
        prepared = await updater.prepareInstall(target);
      } catch {
        installing = false;
        if (updater.status !== "error") updater.set("error", { issue: "handoff" });
        return;
      }
      if (prepared.action !== "install") {
        installing = false;
        return;
      }
      updater.set("installing", { waiting: false, error: undefined });
      try {
        if (daemonModule && resolvedDaemonRuntime) {
          // Only an explicit install from the default profile may repair a lost registration.
          if (defaultInstall) {
            let confirmedRepair;
            await repairDefaultInstallProfile({
              ...installProfile,
              confirm: async () => {
                const { response } = await dialog.showMessageBox(window, {
                  type: "question",
                  title: "修复更新登记",
                  message: "这台电脑上的 NexBot 是否只使用过默认数据目录？",
                  detail: "安装登记不完整。若使用过 --profile 指定其他目录或不确定，请取消更新。",
                  buttons: ["仅使用默认目录，修复并更新", "取消"],
                  defaultId: 1,
                  cancelId: 1,
                  noLink: true,
                });
                confirmedRepair = response === 0;
                return confirmedRepair;
              },
            });
            if (confirmedRepair === false) {
              installing = false;
              updater.restoreReady();
              return;
            }
            // A confirmation dialog can outlive the package verified by prepareInstall().
            if (confirmedRepair && !(await updater.matchesFile(prepared.file, prepared.offer))) {
              updater.clearReady();
              throw new Error("更新文件已丢失或损坏，请重新检查更新");
            }
          }
          const handoff = await prepareClientHandoff(prepared);
          if (!handoff.ok) {
            installing = false;
            if (!handoff.cancelled && updater.status !== "error") {
              if (!updater.restoreReady(undefined, handoffIssue(handoff.reason))) updater.set("error", { issue: "package" });
            }
            return;
          }
        } else {
          if (
            daemonModule &&
            (await hasAnyActiveProfileForInstall({
              daemonModule,
              installDir,
              fallbackProfileDir: effectiveUserData,
            }).catch(() => true))
          ) {
            installing = false;
            throw new Error("后台仍在运行，请先选择「完全退出并停止后台」后再更新");
          }
          const launchArgs = buildUpdateRelaunchArgs(process.argv);
          await runInstallerAfterExit({ downloaded: prepared.file, currentExe: process.execPath, pid: process.pid, args: launchArgs });
        }
      } catch {
        installing = false;
        if (!updater.restoreReady(undefined, "handoff")) {
          updater.clearReady();
          updater.set("error", { issue: "package", progress: undefined });
        }
      }
      setTimeout(() => quitApp(), 50);
    });
    resuming = !!saved;
    await window.loadURL(connectionPage);
    if (profile && process.env.NEX_CLIENT_SMOKE_OUTPUT) writeFileSync(process.env.NEX_CLIENT_SMOKE_OUTPUT, JSON.stringify({ pid: process.pid, profile: app.getPath("userData") }));
    if (saved) try { await login({ resume: true }); } catch (error) {
      if (error.cancelled) return;
      resuming = false; connectionError = error.message;
      if ([401, 409].includes(error.status)) {
        // Consult Daemon before clearing saved login on a stale startup 401/409 — NEVER clear on 403 or network/IPC failure (S2.09 / S2.17 / R05).
        if (daemon) {
          let auth;
          try {
            auth = await daemon.checkSessionAuth(lastAuthoritativeSession);
          } catch {
            auth = { action: "network_error" };
          }
          if (auth?.action === "use_newer_token" || auth?.action === "valid") {
            if (auth.session?.token && auth.session?.origin) {
              saved = { ...saved, origin: auth.session.origin, token: auth.session.token, sessionId: auth.session.sessionId || saved.sessionId, expiresAt: auth.session.expiresAt || saved.expiresAt };
            }
            await login({ resume: true }).catch(() => {});
            return;
          }
          if (auth?.action !== "invalidated") {
            await window.reload();
            return;
          }
        }
        if (existsSync(credentials)) unlinkSync(credentials);
        saved = undefined;
      }
      await window.reload();
    }
  }).catch((error) => { dialog.showErrorBox("NexBot Client 无法启动", error.message); app.quit(); });
}
