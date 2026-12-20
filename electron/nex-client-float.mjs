import { app, BrowserWindow, clipboard, dialog, globalShortcut, ipcMain, Menu, screen } from "electron";
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { installClipboardImagePaste } from "./nex-client-clipboard.mjs";
import { anchorForBody, floatLayout, resizeFloat } from "./nex-client-float-layout.mjs";

const preload = fileURLToPath(new URL("./nex-client-float-preload.cjs", import.meta.url));
const displayEvents = ["display-added", "display-removed", "display-metrics-changed"];
const compact = (view) => view.mode === "orb" || view.mode === "bar";
const validSize = (value) => Number.isSafeInteger(value) && value > 0 && value < 32768;

// One opt-in window per login. No session identifiers, previews, credentials or
// drafts go in the preferences file. The window shares the in-memory cookie jar.
export function createClientFloat({ owner, getOrigin, changed, expired, showMain, hideMain }) {
  const prefs = path.join(app.getPath("userData"), "float.json");
  let anchor, chat = { width: 408, height: 494 }, permanent = false, dark = false;
  try {
    const saved = JSON.parse(readFileSync(prefs, "utf8"));
    if (Number.isSafeInteger(saved.x) && Number.isSafeInteger(saved.y)) anchor = { x: saved.x, y: saved.y };
    if (validSize(saved.width) && validSize(saved.height)) chat = { width: Math.max(338, saved.width), height: Math.max(380, saved.height) };
    permanent = saved.permanent === true;
  } catch { /* first use, or unreadable preferences */ }
  function save() {
    try { writeFileSync(prefs, JSON.stringify({ ...anchor, ...chat, permanent })); } catch { /* keep in memory */ }
  }
  let popup, home, ready = false, requestedKey, layout, view, drag, hideOwnerOnShow = false, shapeTimer;
  const shortcuts = new Set();
  const owns = (contents) => Boolean(popup && !popup.isDestroyed() && home && getOrigin() === home
    && contents === popup.webContents && contents.getURL() === home + "/");
  const accepts = (event) => owns(event.sender) && event.senderFrame === event.sender.mainFrame && event.senderFrame?.url === home + "/";
  function send(type, data = {}) {
    if (ready && owns(popup?.webContents)) popup.webContents.send("nex:float", { type, ...data });
  }
  function close() { popup?.destroy(); }
  function applyShape(deferShrink) {
    if (!popup || popup.isDestroyed() || !layout || !view) return;
    clearTimeout(shapeTimer);
    shapeTimer = undefined;
    const shouldTuck = view.mode === "orb" && view.tucked && !view.preview && layout.edge && !drag;
    if (!shouldTuck) {
      popup.setShape(layout.preview ? [layout.body, layout.preview] : [layout.body]);
      return;
    }
    const peek = 22;
    const { x, y, width, height } = layout.body;
    const strip = [{ x: layout.right ? x + width - peek : x, y, width: peek, height }];
    if (deferShrink === true) {
      // Wait until the CSS slide-into-edge transition completes before shrinking the HWND region.
      shapeTimer = setTimeout(() => {
        shapeTimer = undefined;
        if (popup && !popup.isDestroyed() && view?.mode === "orb" && view?.tucked && !view?.preview && layout?.edge && !drag) {
          popup.setShape(strip);
        }
      }, 300);
    } else {
      popup.setShape(strip);
    }
  }
  function place(deferShrink = false) {
    if (!ready || !popup || !view) return;
    const area = screen.getDisplayNearestPoint(anchor).workArea;
    const previous = layout;
    layout = floatLayout(area, anchor, chat, view);
    popup.setBounds(layout.bounds);
    // A plain drag needs only a native move, not a new shape and React render per pixel.
    if (previous && !previous.preview && !layout.preview && previous.right === layout.right && previous.edge === layout.edge
      && previous.body.width === layout.body.width && previous.body.height === layout.body.height) return;
    // Exclude the large empty corner next to a two-line notification (or hidden orb half) from hit testing.
    applyShape(deferShrink);
    send("layout", { body: layout.body, preview: layout.preview, right: layout.right, edge: layout.edge });
  }
  function changeView(next) {
    if (!next || !["orb", "bar", "list", "chat"].includes(next.mode)) return;
    const wasCompact = !view || compact(view);
    const wasTucked = Boolean(view?.tucked);
    view = { mode: next.mode, preview: next.preview === true, wide: next.wide === true,
      tucked: next.tucked === true,
      barWidth: validSize(next.barWidth) ? Math.max(160, Math.min(next.barWidth, 340)) : 246 };
    if (!compact(view) && wasCompact) {
      popup.setFocusable(true);
      popup.setSkipTaskbar(true);
    }
    if (compact(view) && !wasCompact) {
      if (popup.isFocused()) popup.blur();
      popup.setFocusable(false);
    }
    const enteringTuck = view.tucked && !wasTucked;
    place(enteringTuck);
    if (view.tucked !== wasTucked) applyShape(enteringTuck);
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
    anchor = anchorForBody(area, body, end && !edge);
    place();
    if (end) { drag = undefined; save(); }
  }
  function menu() {
    const win = popup;
    Menu.buildFromTemplate([
      { label: "常驻状态条", type: "checkbox", checked: permanent, click: () => {
        if (win !== popup) return;
        permanent = !permanent;
        save();
        send("dock", { permanent });
      } },
      { label: "会话列表", click: () => send("list") },
      { label: "打开 NexBot", click: () => { showMain(); close(); } },
      { type: "separator" },
      { label: "关闭悬浮窗", click: () => { if (win === popup) close(); } },
    ]).popup({ window: win });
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
      send("init", { key: requestedKey, permanent, dark, toggle: shortcuts.has("Alt+Q"), voice: shortcuts.has("Alt+Shift+Q") });
      return;
    }
    if (!ready) return;
    if (action === "layout") changeView(data);
    else if (action === "menu" && view && compact(view)) menu();
    else if (action === "start" && layout) {
      const edge = ["nw", "ne", "sw", "se"].includes(data) && view.mode === "chat" && !view.wide ? data : null;
      const { body, bounds } = layout;
      drag = { edge, point: screen.getCursorScreenPoint(), start: { ...body, x: bounds.x + body.x, y: bounds.y + body.y } };
      if (view.tucked) { view.tucked = false; applyShape(false); }
    } else if (action === "move" || action === "end") move(action === "end");
    else if (action === "main") { showMain(); close(); }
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
    const area = screen.getDisplayMatching(owner.getBounds()).workArea;
    anchor ??= { x: area.x + area.width - 40, y: area.y + Math.round(area.height * 0.7) };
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
      clearTimeout(shapeTimer);
      shapeTimer = undefined;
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
  return { open, close, owns, accepts, isOpen: () => Boolean(popup), theme(value) { dark = value; send("theme", { dark }); } };
}
