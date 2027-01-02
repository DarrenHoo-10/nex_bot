const { contextBridge, ipcRenderer } = require("electron");
if (process.platform === "win32" && process.isMainFrame) {
  ipcRenderer.on("nex:session-expired", () => window.dispatchEvent(new Event("nex-session-expired")));
  ipcRenderer.on("nex:auth-check-needed", (_event, detail) =>
    window.dispatchEvent(new CustomEvent("nex-auth-check-needed", { detail: detail && typeof detail === "object" ? detail : undefined })),
  );
  window.addEventListener("DOMContentLoaded", () => {
    let previous;
    const syncTheme = () => {
      const dark = document.querySelector(".workspace-stage")?.getAttribute("data-dark") === "1";
      if (dark !== previous) { previous = dark; ipcRenderer.send("client:chrome-theme", dark); }
    };
    new MutationObserver(syncTheme).observe(document.documentElement, { subtree: true, childList: true, attributes: true, attributeFilter: ["data-dark"] });
    syncTheme();
  });
}
contextBridge.exposeInMainWorld("nex", {
  mode: "client",
  ...(process.isMainFrame ? { cancelCliRequest: id => ipcRenderer.send("client:cancel-cli-request", id), workspaceReady: () => ipcRenderer.invoke("client:workspace-ready") } : {}),
  platform: process.platform === "win32" ? "win32" : undefined,
  ...(process.platform === "win32" && process.isMainFrame ? {
    openFloat: key => ipcRenderer.invoke("client:open-float", key),
    floatSettings: {
      read: () => ipcRenderer.invoke("client:float-settings"),
      update: patch => ipcRenderer.invoke("client:float-settings", patch),
      listen(callback) {
        const listener = (_event, value) => callback(value);
        ipcRenderer.on("nex:float-settings", listener);
        return () => ipcRenderer.removeListener("nex:float-settings", listener);
      },
    },
    onFloatSession(callback) {
      const listener = (_event, key) => callback(key);
      ipcRenderer.on("nex:float-session", listener);
      return () => ipcRenderer.removeListener("nex:float-session", listener);
    },
  } : {}),
  saveTranscriptPdf: () => ipcRenderer.invoke("client:save-transcript-pdf"),
  deviceState: () => ipcRenderer.invoke("client:device-state"),
  setCliAgentsEnabled: (enabled) => ipcRenderer.invoke("client:cli-agents-enabled", enabled),
  setComputerEnabled: (enabled) => ipcRenderer.invoke("client:computer-enabled", enabled),
  reconcileDevice: (id, version) => ipcRenderer.invoke("client:device-reconcile", id, version),
  stopDevice: () => ipcRenderer.invoke("client:device-stop"),
  listModels: (settings) => ipcRenderer.invoke("client:list-models", settings),
  rememberLogin: (session) => ipcRenderer.invoke("client:remember-login", session),
  forgetLogin: () => ipcRenderer.invoke("client:forget-login"),
  checkSessionAuth: (context) => ipcRenderer.invoke("client:check-session-auth", context),
  onSessionChanged: (callback) => {
    if (typeof callback !== "function") return () => {};
    const listener = (_event, snapshot) => { if (snapshot && typeof snapshot === "object") callback(snapshot); };
    ipcRenderer.on("nex:session-changed", listener);
    return () => ipcRenderer.removeListener("nex:session-changed", listener);
  },
  connect: (settings) => ipcRenderer.invoke("client:connect", settings),
  loginMethods: (origin) => ipcRenderer.invoke("client:login-methods", origin),
  continueEmail: (fields) => ipcRenderer.invoke("client:registration", "continue", fields),
  requestRegistrationCode: (fields) => ipcRenderer.invoke("client:registration", "code", fields),
  registerEmail: (fields) => ipcRenderer.invoke("client:registration", "create", fields),
  startLogin: (settings) => ipcRenderer.invoke("client:login-start", settings),
  cancelLogin: () => ipcRenderer.invoke("client:cancel-login"),
  connection: () => ipcRenderer.invoke("client:connection"),
  cancelResume: () => ipcRenderer.invoke("client:cancel-resume"),
  disconnect: () => ipcRenderer.invoke("client:disconnect"),
  openExternal: (url) => ipcRenderer.invoke("client:external", url),
  focusWindow: () => ipcRenderer.invoke("client:focus-window"),
  openPath: (target) => ipcRenderer.invoke("client:open-path", target),
  revealPath: (target) => ipcRenderer.invoke("client:reveal-path", target),
  localMediaUrl: (target) => ipcRenderer.invoke("client:local-media-url", target),
  preferences: () => Promise.resolve({ openAtLogin: false, notifications: false }),
  quit: () => ipcRenderer.invoke("client:quit"),
  closeWindow: () => ipcRenderer.invoke("client:quit"),
  updateState: () => ipcRenderer.invoke("client:update-state"),
  checkUpdate: () => ipcRenderer.invoke("client:update-check"),
  installUpdate: () => ipcRenderer.invoke("client:update-install"),
  cancelUpdateWait: () => ipcRenderer.invoke("client:update-cancel-wait"),
  recheckUpdate: () => ipcRenderer.invoke("client:update-recheck"),
  copySensitive: (text) => ipcRenderer.invoke("client:copy-sensitive", text),
  showLinkContextMenu: (target) => ipcRenderer.invoke("client:link-context-menu", target),
  copyImage: (payload) => ipcRenderer.invoke("client:copy-image", payload),
  setContentProtection: (on) => ipcRenderer.invoke("client:content-protection", on),
  onUpdateState: (callback) => {
    if (typeof callback !== "function") return () => {};
    const listener = (_event, state) => { if (state && typeof state.status === "string") callback(state); };
    ipcRenderer.on("nex:update-state", listener);
    return () => ipcRenderer.removeListener("nex:update-state", listener);
  },
  onClipboardImage: (callback) => {
    if (typeof callback !== "function") return () => {};
    const listener = (_event, payload) => {
      if (!payload || typeof payload.name !== "string" || typeof payload.type !== "string" || !payload.bytes) return;
      let bytes = payload.bytes;
      if (!(bytes instanceof Uint8Array)) {
        try { bytes = new Uint8Array(bytes); } catch { return; }
      }
      if (!bytes.byteLength) return;
      callback({ name: payload.name, type: payload.type, bytes });
    };
    ipcRenderer.on("nex:clipboard-image", listener);
    return () => ipcRenderer.removeListener("nex:clipboard-image", listener);
  },
});
