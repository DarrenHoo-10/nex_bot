import { app, BrowserWindow, clipboard, dialog, ipcMain, Menu, nativeImage, powerMonitor, safeStorage, shell, Tray } from "electron";
import { randomBytes, randomUUID, createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync, existsSync, unlinkSync } from "node:fs";
import { writeFile } from "node:fs/promises";
import { isIP } from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { remoteClipboardWriteAllowed, trustedMicrophoneAllowed } from "./app-permissions.mjs";
import { ClientDevice } from "./nex-client-device.mjs";
import { installLocalUi } from "./nex-client-ui.mjs";
import { installClipboardImagePaste } from "./nex-client-clipboard.mjs";
import { localFileTarget, localMediaResponse, localMediaTarget } from "./nex-client-files.mjs";
import { ClientUpdater, runInstallerAfterExit } from "./nex-client-update.mjs";
import { createClientTray } from "./nex-client-tray.mjs";
import { createClientFloat } from "./nex-client-float.mjs";
import { activateExistingWindow } from "./single-instance.mjs";
import { fetchModelCatalog } from "../shared/model-catalog.mjs";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const profile = process.argv.find((a) => a.startsWith("--profile="))?.slice(10);
app.setName(process.platform === "darwin" && profile ? "NexBot Client Fixture " + createHash("sha256").update(profile).digest("hex").slice(0, 12) : "NexBot Client");
app.setPath("userData", profile ? path.resolve(profile) : path.join(app.getPath("appData"), "NexBotClient"));
if (process.platform === "win32") app.setAppUserModelId("com.nexbot.client");
const defaultOrigin = process.env.NEX_CLIENT_DEFAULT_ORIGIN || "https://bot.nexorai.com.cn";
let device, updater, tray, quitting = false, shuttingDown = false, installing = false;
let window, saved, origin, connectionError = "", resuming = false, loginEpoch = 0, repointed = false;
let floating, floatEpoch;
const LOCAL_MEDIA_PREFIX = "/__nex-local-media/";
const localMediaTokens = new Map();
const floatOrigin = () => !quitting && saved && floatEpoch === loginEpoch ? origin : undefined;
function resetFloat() {
  floatEpoch = undefined;
  floating?.close();
  tray?.refresh();
}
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
  quitting = true;
  ensureProcessExits(installing ? 4000 : 5000);
  app.quit();
};
const cancelled = Object.assign(new Error("已取消"), { cancelled: true });
const credentials = path.join(app.getPath("userData"), "connection.bin");
const clientInstanceFile = path.join(app.getPath("userData"), "client-instance-id");
const connectionPage = pathToFileURL(path.join(root, "electron", "client", "index.html")).href;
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
  const result = await response.json();
  if (!response.ok) throw Object.assign(new Error(result.error ?? "无法连接 Core"), { status: response.status });
  return result;
}
// The cookie has no expiry, so Chromium never writes the token to disk (it is restored from connection.bin).
function setSessionCookie(address, token) {
  return window.webContents.session.cookies.set({ url: address, name: "nex", value: token, httpOnly: true, sameSite: "strict", secure: address.startsWith("https:"), path: "/" });
}
// The device refreshes the login before it expires; keep the saved credential and the window on the rotated token.
async function sessionRefreshed(next) {
  if (!saved || next.sessionId !== saved.sessionId || next.coreId !== saved.coreId) return;
  saved = { ...saved, token: next.token, expiresAt: next.expiresAt };
  writeFileSync(credentials, safeStorage.encryptString(JSON.stringify(saved)), { mode: 0o600 });
  if (origin === saved.origin) await setSessionCookie(saved.origin, saved.token);
}
function clientInstanceId() {
  if (existsSync(clientInstanceFile)) return readFileSync(clientInstanceFile, "utf8").trim();
  const id = randomUUID();
  writeFileSync(clientInstanceFile, id, { mode: 0o600 });
  return id;
}
async function login(settings) {
  await device?.stop();
  const old = saved, epoch = loginEpoch;
  const address = coreOrigin(settings.resume ? (saved?.origin || defaultOrigin) : (settings.origin || defaultOrigin));
  let session, identity;
  if (settings.resume) {
    // A token goes to the origin that issued it over HTTPS, so one round trip is enough; a re-pointed or plain-HTTP origin must prove its Core ID first.
    if (repointed || !address.startsWith("https:")) {
      identity = await request(address, "/api/client/identity");
      if (epoch !== loginEpoch) throw cancelled;
      if (identity.version !== 1 || !identity.coreId) throw new Error("Core 不支持客户端协议 v1");
      if (!old || old.coreId !== identity.coreId || identity.loginRequired !== true) throw Object.assign(new Error("Core 身份已变化，请重新登录"), { status: 409 });
    }
    if (!old) throw Object.assign(new Error("Core 身份已变化，请重新登录"), { status: 409 });
    session = await request(address, "/api/session", { token: old.token });
    if (epoch !== loginEpoch) throw cancelled;
    if (session.coreId !== old.coreId || !session.authenticated) throw Object.assign(new Error("Core 身份或登录状态不匹配"), { status: 409 });
    saved = old;
  } else {
    identity = await request(address, "/api/client/identity");
    if (epoch !== loginEpoch) throw cancelled;
    if (identity.version !== 1 || !identity.coreId) throw new Error("Core 不支持客户端协议 v1");
    const host = new URL(address).hostname;
    const localFixture = ["127.0.0.1", "localhost", "[::1]"].includes(host) || (isIP(host) === 4 && /^(127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(host));
    if (!address.startsWith("https:") && !localFixture) throw new Error("账号登录需要 HTTPS 后端地址，请为服务配置 HTTPS 连接");
    if (identity.loginRequired !== true || !identity.loginMethods?.includes("password")) throw new Error("后端须启用 NexorAI 账号登录");
    if (!identity.initialized) throw new Error("后端尚未关联账号，请先在服务器运行 init 完成初始化");
    const transaction = await request(address, "/api/auth/start", { account: settings.email, name: settings.name, clientInstanceId: clientInstanceId() });
    session = await request(address, "/api/auth/respond", { ...transaction, password: settings.password });
    if (epoch !== loginEpoch) throw cancelled;
    if (session.coreId !== identity.coreId) throw new Error("Core 身份在登录期间发生变化");
    saved = { origin: address, account: String(settings.email).trim().toLowerCase(), name: String(settings.name), token: session.token, coreId: session.coreId, sessionId: session.sessionId, expiresAt: session.expiresAt };
    writeFileSync(credentials, safeStorage.encryptString(JSON.stringify(saved)), { mode: 0o600 });
  }
  // Resuming keeps the HTTP cache and the Agent view preferences in localStorage; a new login starts clean.
  if (!settings.resume) await window.webContents.session.clearStorageData({ storages: ["cookies", "localstorage", "indexdb", "websql", "filesystem", "serviceworkers", "cachestorage"] });
  await setSessionCookie(address, saved.token);
  origin = address;
  connectionError = "";
  resuming = false;
  if (epoch !== loginEpoch) throw cancelled;
  await device?.start(saved);
  if (epoch !== loginEpoch) throw cancelled;
  floatEpoch = epoch;
  tray?.refresh();
  await window.loadURL(origin + "/");
  void updater?.check(origin, { background: true });
}
if (!app.requestSingleInstanceLock() || process.argv.includes("--quit")) quitApp();
else {
  app.on("second-instance", (_event, args) => {
    if (args.includes("--quit")) quitApp();
    else if (!shuttingDown) {
      if (tray?.isHidden()) tray.show();
      else activateExistingWindow([window]);
    }
  });
  app.on("window-all-closed", () => { if (quitting || !tray) app.quit(); });
  app.on("before-quit", (event) => {
    clearSensitiveClipboard();
    quitting = true;
    resetFloat();
    tray?.destroy();
    tray = undefined;
    ensureProcessExits(installing ? 4000 : 5000);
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
    if (existsSync(credentials)) saved = JSON.parse(safeStorage.decryptString(readFileSync(credentials)));
    const overrideOrigin = process.argv.find((a) => a.startsWith("--origin="))?.slice(9) ?? process.env.NEX_CORE_ORIGIN;
    const targetOrigin = overrideOrigin ? coreOrigin(overrideOrigin) : undefined;
    // An explicit override re-points a saved login; resume still verifies the Core ID before any token is sent.
    if (saved && targetOrigin && saved.origin !== targetOrigin) {
      saved = { ...saved, origin: targetOrigin }; repointed = true;
      writeFileSync(credentials, safeStorage.encryptString(JSON.stringify(saved)), { mode: 0o600 });
    }
    const titleBarOverlay = { color: "#00000000", symbolColor: "#536174", height: 44 };
    window = new BrowserWindow({ width: 1240, height: 880, minWidth: 760, minHeight: 600, title: "NexBot", icon: path.join(root, "electron", "client", "nexbot-icon.png"), autoHideMenuBar: true,
      ...(process.platform === "win32" ? { titleBarStyle: "hidden", titleBarOverlay } : {}),
      webPreferences: { preload: path.join(root, "electron", "nex-client-preload.cjs"), contextIsolation: true, sandbox: true, nodeIntegration: false, partition: `nex-client-${randomBytes(12).toString("hex")}` } });
    if (process.platform === "win32") {
      floating = createClientFloat({
        owner: window, getOrigin: floatOrigin, changed: () => tray?.refresh(),
        showMain: () => tray?.show() || activateExistingWindow([window]),
        expired: () => window.webContents.send("nex:session-expired"),
      });
      window.once("closed", resetFloat);
      ipcMain.handle("client:open-float", (event, key) => {
        validate(event);
        if (!floatOrigin() || event.senderFrame.url === connectionPage || typeof key !== "string" || key.length > 1024) throw new Error("无法打开悬浮窗");
        floating.open(key);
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
    const resourceRoot = app.isPackaged ? process.resourcesPath : path.join(root, "dist-personal");
    const executorFile = path.join(resourceRoot, "client-executor", "client-node", "client-node.js");
    if (existsSync(executorFile)) {
      const { createClientNode } = await import(pathToFileURL(executorFile).href);
      device = new ClientDevice({
        directory: path.join(app.getPath("userData"), "devices"),
        safeStorage,
        request,
        createNode: createClientNode,
        changed: () => tray?.refresh(),
        sessionRefreshed,
        machineId: clientInstanceId(),
      });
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
          toggle: () => floating.isOpen() ? floating.close() : floating.open(),
        } : undefined,
        onQuit: quitApp,
      });
    } catch {
      tray = undefined;
    }
    window.on("close", (event) => {
      if (quitting || shuttingDown || installing || !tray) return;
      event.preventDefault();
      tray.hide(window);
    });
    window.on("show", () => tray?.windowShown(window));
    // The NSIS uninstaller is present only after installation, including in a custom install directory.
    const uninstaller = path.join(path.dirname(process.execPath), `Uninstall ${path.basename(process.execPath)}`);
    if (process.platform === "win32" && app.isPackaged && existsSync(uninstaller)) {
      updater = new ClientUpdater({ version: app.getVersion(), directory: path.join(app.getPath("userData"), "updates"), changed: (state) => { if (!window?.isDestroyed()) window.webContents.send("nex:update-state", state); } });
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
    const installedLocalUi = installLocalUi(window.webContents.session, existsSync(bundledUi) ? bundledUi : path.join(root, "ui"), () => origin, handleLocalMedia);
    if (!installedLocalUi) {
      const protocolHandler = (req) => handleLocalMedia(req) ?? window.webContents.session.fetch(req, { bypassCustomProtocolHandlers: true });
      window.webContents.session.protocol.handle("https", protocolHandler);
      window.webContents.session.protocol.handle("http", protocolHandler);
    }
    installClipboardImagePaste(window.webContents, clipboard, () => origin);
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
    ipcMain.handle("client:connection", (event) => { validate(event, true); return { origin: saved?.origin ?? targetOrigin ?? defaultOrigin, name: saved?.name || os.hostname() || "我的电脑", saved: !!saved, resuming, error: connectionError }; });
    ipcMain.handle("client:list-models", async (event, settings) => {
      validate(event);
      if (!saved || !origin || event.senderFrame?.url === connectionPage) throw new Error("请先登录");
      return fetchModelCatalog(settings);
    });
    const requireDevice = (event) => { validate(event); if (!saved || !origin || !device) throw new Error("请先登录并安装完整客户端"); return device; };
    ipcMain.handle("client:device-state", (event) => { validate(event); return saved && origin && device ? device.state() : { available: false }; });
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
    ipcMain.handle("client:device-stop", async (event) => { validate(event); floating?.close(); await device?.stop({ revoke: true }); });
    ipcMain.handle("client:cancel-resume", (event) => { validate(event, true); loginEpoch++; resetFloat(); resuming = false; void device?.stop(); });
    ipcMain.handle("client:connect", async (event, settings) => {
      validate(event, true); loginEpoch++; resetFloat(); resuming = !!settings.resume;
      try { await login(settings); } catch (error) { resuming = false; if (!error.cancelled) connectionError = error.message; throw error; }
    });
    ipcMain.handle("client:remember-login", async (event, loginSession) => {
      validate(event);
      if (!saved || !loginSession || loginSession.coreId !== saved.coreId || !/^[A-Za-z0-9_-]{43}$/.test(loginSession.token)) throw new Error("Invalid login session");
      const epoch = ++loginEpoch;
      resetFloat();
      const verified = await request(origin, "/api/session", { token: loginSession.token });
      if (epoch !== loginEpoch || !saved) throw cancelled;
      if (!verified.authenticated || verified.coreId !== saved.coreId || verified.sessionId !== loginSession.sessionId) throw new Error("登录已失效，请重新连接");
      await device?.stop();
      if (epoch !== loginEpoch || !saved) throw cancelled;
      saved = { ...saved, account: undefined, token: loginSession.token, sessionId: verified.sessionId, expiresAt: verified.expiresAt };
      writeFileSync(credentials, safeStorage.encryptString(JSON.stringify(saved)), { mode: 0o600 });
      await device?.start(saved);
      if (epoch === loginEpoch) { floatEpoch = epoch; tray?.refresh(); }
    });
    ipcMain.handle("client:forget-login", async (event) => {
      // Returning to the login screen (e.g. session expiry) stops the local executor without
      // revoking the device record on Core; explicit logout already calls client:device-stop.
      validate(event); loginEpoch++; resetFloat(); localMediaTokens.clear(); await device?.stop(); resuming = false; connectionError = ""; if (existsSync(credentials)) unlinkSync(credentials);
      saved = undefined; origin = undefined; tray?.refresh(); await window.webContents.session.clearStorageData(); await window.loadURL(connectionPage);
    });
    ipcMain.handle("client:disconnect", async (event) => {
      validate(event);
      loginEpoch++; resetFloat(); localMediaTokens.clear(); await device?.stop({ revoke: true });
      if (saved) await request(saved.origin, "/api/auth/logout", {}, saved.token).catch(() => {});
      saved = undefined; origin = undefined; tray?.refresh();
      if (existsSync(credentials)) unlinkSync(credentials);
      await window.webContents.session.clearStorageData(); await window.loadURL(connectionPage);
    });
    ipcMain.handle("client:external", async (event, value) => { validate(event); const url = new URL(value); if (!["http:", "https:"].includes(url.protocol) || url.username || url.password) throw new Error("Invalid URL"); await shell.openExternal(url.href); });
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
    ipcMain.handle("client:quit", (event) => { validate(event); setTimeout(() => quitApp(), 50); });
    const unsupportedUpdate = () => ({ status: "unsupported", current: app.isPackaged ? app.getVersion() : "开发版" });
    ipcMain.handle("client:update-state", (event) => { validate(event); return updater?.state() ?? unsupportedUpdate(); });
    ipcMain.handle("client:update-check", (event) => {
      validate(event);
      if (!updater) return unsupportedUpdate();
      const target = origin ?? saved?.origin;
      if (!target) throw new Error("请先连接服务");
      return updater.check(target, { background: false });
    });
    ipcMain.handle("client:update-install", async (event) => {
      validate(event);
      if (!updater) throw new Error("更新尚未就绪");
      if (installing) return;
      installing = true;
      const target = origin ?? saved?.origin;
      let prepared;
      try {
        prepared = await updater.prepareInstall(target);
      } catch (error) {
        installing = false;
        throw error;
      }
      if (prepared.action !== "install") {
        installing = false;
        return;
      }
      try {
        await runInstallerAfterExit({ downloaded: prepared.file, currentExe: process.execPath, pid: process.pid, args: process.argv.filter((value) => /^--(profile|origin)=/.test(value)) });
      } catch (error) {
        installing = false;
        const message = error instanceof Error ? error.message : "无法启动安装程序";
        if (!existsSync(prepared.file)) {
          updater.clearReady();
          updater.set("error", { error: message, progress: undefined });
        } else {
          updater.restoreReady(message);
        }
        throw error;
      }
      setTimeout(() => quitApp(), 50);
    });
    resuming = !!saved;
    await window.loadURL(connectionPage);
    if (profile && process.env.NEX_CLIENT_SMOKE_OUTPUT) writeFileSync(process.env.NEX_CLIENT_SMOKE_OUTPUT, JSON.stringify({ pid: process.pid, profile: app.getPath("userData") }));
    if (saved) try { await login({ resume: true }); } catch (error) {
      if (error.cancelled) return;
      resuming = false; connectionError = error.message;
      if ([401, 403, 409].includes(error.status)) { if (existsSync(credentials)) unlinkSync(credentials); saved = undefined; }
      await window.reload();
    }
  }).catch((error) => { dialog.showErrorBox("NexBot Client 无法启动", error.message); app.quit(); });
}
