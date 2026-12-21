const { contextBridge, ipcRenderer } = require("electron");

if (process.isMainFrame && process.platform === "win32") {
  const post = (action, data) => ipcRenderer.send("client:float", action, data);
  const subscribe = (channel, callback) => {
    const listener = (_event, value) => callback(value);
    ipcRenderer.on(channel, listener);
    return () => ipcRenderer.removeListener(channel, listener);
  };
  // No device, login, file system, updater or general-purpose IPC access here.
  contextBridge.exposeInMainWorld("nex", {
    platform: "win32",
    mode: "client",
    cancelCliRequest: id => ipcRenderer.send("client:cancel-cli-request", id),
    floating: {
      listen(callback) {
        const off = subscribe("nex:float", callback);
        post("ready");
        return off;
      },
      layout: view => post("layout", view),
      start: edge => post("start", edge),
      move: () => post("move"),
      end: () => post("end"),
      menu: () => post("menu"),
      main: () => post("main"),
      expired: version => post("expired", version && typeof version === "object" ? version : undefined),
    },
    onClipboardImage: callback => subscribe("nex:clipboard-image", image => {
      if (image?.type !== "image/png" || !image.bytes?.length) return;
      callback({ name: image.name, type: image.type, bytes: new Uint8Array(image.bytes) });
    }),
    copySensitive: text => ipcRenderer.invoke("client:copy-sensitive", text),
    setContentProtection: on => ipcRenderer.invoke("client:content-protection", on),
  });
}
