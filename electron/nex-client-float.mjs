import { app, BrowserWindow, clipboard, dialog, globalShortcut, ipcMain, screen } from "electron";
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { installClipboardImagePaste } from "./nex-client-clipboard.mjs";
import { anchorForBody, floatLayout, resizeFloat } from "./nex-client-float-layout.mjs";

const preload = fileURLToPath(new URL("./nex-client-float-preload.cjs", import.meta.url));
const displayEvents = ["display-added", "display-removed", "display-metrics-changed"];
const compact = (view) => view.mode === "orb";
const validSize = (value) => Number.isSafeInteger(value) && value > 0 && value < 32768;

// One opt-in window per login. No session identifiers, previews, credentials or
// drafts go in the preferences file. The window shares the in-memory cookie jar.
export function createClientFloat({ owner, getOrigin, changed, expired, showMain, hideMain, getScope, getDeviceId }) {
  const prefs = path.join(app.getPath("userData"), "float.json");
  let anchor, chat = { width: 408, height: 494 }, dark = false;
  try {
    const saved = JSON.parse(readFileSync(prefs, "utf8"));
    if (Number.isSafeInteger(saved.x) && Number.isSafeInteger(saved.y)) anchor = { x: saved.x, y: saved.y };
    if (validSize(saved.width) && validSize(saved.height)) chat = { width: Math.max(338, saved.width), height: Math.max(380, saved.height) };
  } catch { /* first use, or unreadable preferences */ }
  function save() {
    try { writeFileSync(prefs, JSON.stringify({ ...anchor, ...chat })); } catch { /* keep in memory */ }
  }
  const optionsFile = path.join(app.getPath("userData"), "float-options.json");
  let options = { enabled: false, snap: true, usage: true, period: "week", scope: "local" };
  let accounts = {};
  function sanitize(raw) {
    const next = { ...options };
    for (const key of ["enabled", "snap", "usage"]) if (typeof raw?.[key] === "boolean") next[key] = raw[key];
    if (raw?.period === "week" || raw?.period === "fiveHour") next.period = raw.period;
    if (raw?.scope === "local" || raw?.scope === "all") next.scope = raw.scope;
    return next;
  }
  try {
    const saved = JSON.parse(readFileSync(optionsFile, "utf8"));
    options = sanitize(saved);
    if (saved?.accounts && typeof saved.accounts === "object" && !Array.isArray(saved.accounts)) {
      accounts = saved.accounts;
    }
  } catch { /* default to opt-in */ }

  let popup, home, ready = false, requestedKey, layout, view, drag, hideOwnerOnShow = false;
  let lastDeviceId;
  function preferences() {
    const account = accounts[getScope()];
    return { ...options, deviceId: getDeviceId(), account: typeof account === "string" ? account : "" };
  }
  function notifyPreferences() {
    if (!getOrigin() || owner.isDestroyed() || owner.webContents.isDestroyed()) return;
    const value = preferences();
    lastDeviceId = value.deviceId;
    send("preferences", { preferences: value });
    if (owner.webContents.getURL().startsWith(getOrigin() + "/")) owner.webContents.send("nex:float-settings", value);
  }
  function defaultAnchor() {
    const area = screen.getDisplayMatching(owner.getBounds()).workArea;
    return { x: area.x + area.width - 40, y: area.y + Math.round(area.height * 0.7) };
  }
  function configure(patch) {
    const scope = getScope();
    if (!getOrigin() || !scope) throw new Error("工作区尚未就绪");
    const next = sanitize(patch);
    const selections = { ...accounts };
    if (typeof patch?.account === "string" && patch.account.length <= 1024) {
      // A new login can have a new session ID. Bound the history while preserving
      // isolation when an OAuth sign-in supplies no stable user identifier.
      delete selections[scope];
      if (patch.account) selections[scope] = patch.account;
      const keys = Object.keys(selections);
      for (const old of keys.slice(0, Math.max(0, keys.length - 32))) delete selections[old];
    }
    writeFileSync(optionsFile, JSON.stringify({ ...next, accounts: selections }), { mode: 0o600 });
    options = next;
    accounts = selections;
    if (patch?.resetPosition === true) { anchor = defaultAnchor(); save(); place(); }
    if (patch?.enabled === false) close();
    notifyPreferences();
    return preferences();
  }
  function autoShow() {
    if (options.enabled && !popup && !owner.isDestroyed() && (owner.isMinimized() || !owner.isVisible())) open();
  }
  function workspaceReady() {
    // The gate closes the old popup on reset. Push the new scope even if its
    // device ID matches the previous login.
    notifyPreferences();
    autoShow();
  }
  function deviceChanged() {
    if (getOrigin() && getDeviceId() !== lastDeviceId) notifyPreferences();
  }
  const shortcuts = new Set();
  const owns = (contents) => Boolean(popup && !popup.isDestroyed() && home && getOrigin() === home
    && contents === popup.webContents && contents.getURL() === home + "/");
  const accepts = (event) => owns(event.sender) && event.senderFrame === event.sender.mainFrame && event.senderFrame?.url === home + "/";
  function send(type, data = {}) {
    if (ready && owns(popup?.webContents)) popup.webContents.send("nex:float", { type, ...data });
  }
  function close() { popup?.destroy(); }
  function place() {
    if (!ready || !popup || !view) return;
    const area = screen.getDisplayNearestPoint(anchor).workArea;
    const previous = layout;
    layout = floatLayout(area, anchor, chat, view);
    popup.setBounds(layout.bounds);
    if (previous && !previous.preview && !layout.preview && !previous.card && !layout.card
      && previous.right === layout.right && previous.edge === layout.edge
      && previous.body.width === layout.body.width && previous.body.height === layout.body.height) return;
    const { body, preview, card, right, edge } = layout;
    popup.setShape([body, card, preview].filter(Boolean));
    send("layout", { body, preview, card, right, edge });
  }
  function changeView(next) {
    if (!next || !["orb", "list", "chat"].includes(next.mode)) return;
    const wasCompact = !view || compact(view);
    view = { mode: next.mode, preview: next.preview === true, wide: next.wide === true,
      cardHeight: validSize(next.cardHeight) ? Math.max(48, Math.min(next.cardHeight, 420)) : 0 };
    if (!compact(view) && wasCompact) {
      popup.setFocusable(true);
      popup.setSkipTaskbar(true);
    }
    if (compact(view) && !wasCompact) {
      if (popup.isFocused()) popup.blur();
      popup.setFocusable(false);
    }
    place();
    if (compact(view)) {
      if (!popup.isVisible()) popup.showInactive();
    } else if (wasCompact || !popup.isVisible()) {
      popup.show();
      popup.focus();
    }
    if (hideOwnerOnShow && popup.isVisible() && (!requestedKey || !compact(view))) {
      hideOwnerOnShow = false;
      hideMain?.();
    }
  }
  function move(end) {
    if (!drag) return;
    const point = screen.getCursorScreenPoint();
    const dx = point.x - drag.point.x, dy = point.y - drag.point.y;
    const { start, edge } = drag;
    if (!drag.moved && Math.hypot(dx, dy) < 4) {
      if (end) drag = undefined;
      return;
    }
    drag.moved = true;
    const area = edge ? screen.getDisplayMatching(start).workArea : screen.getDisplayNearestPoint(point).workArea;
    const body = edge ? resizeFloat(area, start, edge, dx, dy) : { ...start, x: start.x + dx, y: start.y + dy };
    if (edge) chat = { width: body.width, height: body.height };
    anchor = anchorForBody(area, body, end && !edge && options.snap);
    place();
    if (end) { drag = undefined; save(); }
  }
  function register(key, type) {
    try {
      if (globalShortcut.register(key, () => {
        if (!ready || !popup || !view) return;
        if (!compact(view) && !popup.isFocused()) {
          popup.focus();
          if (type === "toggle" && view.mode === "chat") return;
        }
        send(type);
      })) shortcuts.add(key);
    } catch { /* the controls stay available when another app owns the shortcut */ }
  }
  function receive(event, action, data) {
    if (!accepts(event)) return;
    // Route floating-window 401/expired through main-window Daemon authority check instead of tearing down immediately (S2.34).
    if (action === "expired") { expired(data); return; }
    if (action === "ready" && !ready) {
      ready = true;
      register("Alt+Q", "toggle");
      register("Alt+Shift+Q", "voice");
      send("init", { key: requestedKey, preferences: preferences(), dark, toggle: shortcuts.has("Alt+Q"), voice: shortcuts.has("Alt+Shift+Q") });
      return;
    }
    if (!ready) return;
    if (action === "layout") changeView(data);
    else if (action === "start" && layout) {
      const edge = ["nw", "ne", "sw", "se"].includes(data) && view.mode === "chat" && !view.wide ? data : null;
      const { body, bounds } = layout;
      drag = { edge, point: screen.getCursorScreenPoint(), start: { ...body, x: bounds.x + body.x, y: bounds.y + body.y } };
    } else if (action === "move" || action === "end") move(action === "end");
    else if (action === "main") { showMain(typeof data === "string" && data.length <= 1024 ? data : undefined); close(); }
  }
  function open(key, options = {}) {
    const origin = getOrigin();
    if (!origin || owner.isDestroyed()) return;
    if (popup && origin !== home) close();
    requestedKey = key;
    if (options.hideMain) hideOwnerOnShow = true;
    if (popup) {
      if (ready) {
        if (view && !compact(view)) {
          popup.focus();
          if (hideOwnerOnShow) {
            hideOwnerOnShow = false;
            hideMain?.();
          }
        }
        send("open", { key });
      }
      return;
    }
    home = origin;
    anchor ??= defaultAnchor();
    const win = new BrowserWindow({
      width: 64, height: 64, show: false, frame: false, transparent: true, hasShadow: false,
      alwaysOnTop: true, skipTaskbar: true, focusable: false, resizable: false, maximizable: false,
      minimizable: false, fullscreenable: false, title: "NexBot 悬浮窗",
      webPreferences: { preload, session: owner.webContents.session, contextIsolation: true, sandbox: true, nodeIntegration: false },
    });
    popup = win;
    win.setMenu(null);
    win.setAlwaysOnTop(true, "floating");
    const contents = win.webContents;
    contents.setWindowOpenHandler(() => ({ action: "deny" }));
    for (const name of ["will-navigate", "will-redirect", "will-attach-webview"]) contents.on(name, event => event.preventDefault());
    const detachPaste = installClipboardImagePaste(contents, clipboard, () => owns(contents) ? home : undefined);
    const fail = () => {
      if (win !== popup) return;
      hideOwnerOnShow = false;
      close();
      if (!owner.isDestroyed()) void dialog.showMessageBox(owner, { type: "error", message: "悬浮窗加载失败，请检查连接或更新客户端后重试。" });
    };
    // An older Core page must never show the normal desktop in a 64px window.
    const timeout = setTimeout(() => { if (!view) fail(); }, 20_000);
    contents.on("render-process-gone", fail);
    contents.on("did-start-navigation", (_event, _url, inPlace, mainFrame) => {
      if (ready && mainFrame && !inPlace) close();
    });
    for (const name of displayEvents) screen.on(name, place);
    ipcMain.on("client:float", receive);
    win.once("closed", () => {
      clearTimeout(timeout);
      detachPaste();
      for (const name of displayEvents) screen.off(name, place);
      ipcMain.off("client:float", receive);
      for (const key of shortcuts) globalShortcut.unregister(key);
      shortcuts.clear();
      ready = false;
      hideOwnerOnShow = false;
      popup = home = requestedKey = layout = view = drag = undefined;
      changed();
    });
    changed();
    void win.loadURL(home + "/").catch(fail);
  }
  return { open, close, owns, accepts, preferences, configure, workspaceReady, autoShow, deviceChanged, isOpen: () => Boolean(popup), theme(value) { dark = value; send("theme", { dark }); } };
}
