import type { SocketLike } from "./cli-agents/stream";

interface NativeWorkspace {
  request(id: string, path: string, method: string, body: string): void;
  action(id: string, action: string, value: string): void;
  subscribe(id: string, query?: string): void;
  unsubscribe(id: string): void;
  /** Agent mode socket relay: the native side owns the WebSocket and the bearer. */
  streamOpen(id: string): void;
  streamText(id: string, text: string): void;
  streamBinary(id: string, base64: string): void;
  streamClose(id: string, code: string): void;
}
type Reply = { status?: number; body?: string; binary?: string; mime?: string; error?: string; value?: unknown };
type NativeWindow = Window & {
  nex?: unknown;
  __nexReply?: (id: string, reply: Reply) => void;
  __nexEvent?: (id: string, event: string, data: string) => void;
  __nexStream?: (id: string, type: string, data: string) => void;
};

function toBase64(bytes: Uint8Array): string {
  let text = "";
  for (let index = 0; index < bytes.length; index += 0x8000) text += String.fromCharCode(...bytes.subarray(index, index + 0x8000));
  return btoa(text);
}
function fromBase64(text: string): ArrayBuffer {
  const raw = atob(text), bytes = new Uint8Array(raw.length);
  for (let index = 0; index < raw.length; index++) bytes[index] = raw.charCodeAt(index);
  return bytes.buffer;
}

/** Only the APK entry installs this adapter. Credentials stay in the native store. */
export function installAndroidBridge() {
  const host = window as NativeWindow;
  // Android transfers this port to the main frame at the exact bundled origin.
  // No addJavascriptInterface object is exposed to arbitrary child frames.
  let port: MessagePort | undefined;
  let hadPort = false;
  let recoveryTimer: ReturnType<typeof setTimeout> | undefined;
  let recoveryPort: MessagePort | undefined;
  const notifiedErrorStreams = new Set<string>();
  const BRIDGE_RECOVERY_TIMEOUT_MS = 2000;
  const clearRecoveryTimer = () => {
    if (recoveryTimer !== undefined) {
      clearTimeout(recoveryTimer);
      recoveryTimer = undefined;
    }
  };
  type SendMeta = { pendingId?: string; subscribeId?: string; streamId?: string };
  type QueuedMessage = SendMeta & { message: string };
  type PendingEntry = { resolve(value: Reply): void; reject(error: Error): void; sent: boolean };
  interface LiveEventStream extends EventTarget { readonly id: string; readonly query: string; readyState: number; queuedSubscribe: boolean }
  interface LiveStreamSocket { queuedOpen: boolean; receive(type: string, data: string): void }
  const queued: QueuedMessage[] = [];
  const pending = new Map<string, PendingEntry>();
  const streams = new Map<string, LiveEventStream>();
  const sockets = new Map<string, LiveStreamSocket>();
  const failActiveSession = () => {
    const error = new Error("连接已断开，请重试");
    for (const [id, entry] of Array.from(pending)) {
      if (!entry.sent) continue;
      pending.delete(id);
      entry.reject(error);
    }
    for (const stream of streams.values()) {
      if (stream.readyState === 1) stream.readyState = 0;
    }
    for (const [id, socket] of Array.from(sockets)) {
      if (socket.queuedOpen) continue;
      sockets.delete(id);
      try { socket.receive("close", "1006"); } catch { /* ignore */ }
    }
  };
  const failQueuedSession = () => {
    const error = new Error("连接已断开，请重试");
    for (const item of queued.splice(0)) {
      if (item.pendingId) {
        const entry = pending.get(item.pendingId);
        if (entry && !entry.sent) {
          pending.delete(item.pendingId);
          entry.reject(error);
        }
      }
      if (item.subscribeId) {
        const stream = streams.get(item.subscribeId);
        if (stream) stream.queuedSubscribe = false;
      }
      if (item.streamId) {
        const socket = sockets.get(item.streamId);
        if (socket) {
          socket.queuedOpen = false;
          sockets.delete(item.streamId);
          try { socket.receive("close", "1006"); } catch { /* ignore */ }
        }
      }
    }
  };
  const notifyLiveStreamsError = () => {
    for (const stream of Array.from(streams.values())) {
      if (stream.readyState === 2 || notifiedErrorStreams.has(stream.id)) continue;
      notifiedErrorStreams.add(stream.id);
      stream.readyState = 0;
      try { stream.dispatchEvent(new Event("error")); } catch { /* ignore */ }
    }
  };
  const requestPort = () => {
    try { recoveryPort?.postMessage("reattach"); } catch { /* Native also retries on a failed delivery. */ }
  };
  const scheduleRecoveryTimer = () => {
    if (!hadPort || port || recoveryTimer !== undefined) return;
    recoveryTimer = setTimeout(() => {
      recoveryTimer = undefined;
      if (port) return;
      failActiveSession();
      failQueuedSession();
      notifyLiveStreamsError();
      requestPort();
    }, BRIDGE_RECOVERY_TIMEOUT_MS);
  };
  const detachPort = (target: MessagePort, allowRecovery = true) => {
    const wasActive = port === target;
    target.onmessage = null;
    target.onmessageerror = null;
    try {
      if (typeof target.close === "function") target.close();
    } catch { /* ignore */ }
    if (wasActive) {
      port = undefined;
      notifiedErrorStreams.clear();
      failActiveSession();
      if (allowRecovery) { requestPort(); scheduleRecoveryTimer(); }
    }
  };
  const send = (method: string, args: string[], meta?: SendMeta) => {
    const message = JSON.stringify({ method, args });
    if (!port) {
      queued.push({ message, ...meta });
      if (meta?.subscribeId) {
        const stream = streams.get(meta.subscribeId);
        if (stream) stream.queuedSubscribe = true;
      }
      if (meta?.streamId) {
        const socket = sockets.get(meta.streamId);
        if (socket) socket.queuedOpen = true;
      }
      scheduleRecoveryTimer();
      return;
    }
    const current = port;
    try {
      current.postMessage(message);
    } catch (error) {
      detachPort(current);
      throw error;
    }
    if (meta?.pendingId) {
      const entry = pending.get(meta.pendingId);
      if (entry) entry.sent = true;
    }
  };
  const dispatchNative = (raw: unknown) => {
    if (typeof raw !== "string") return;
    let parsed: unknown;
    try { parsed = JSON.parse(raw); } catch { return; }
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return;
    const payload = parsed as { k?: unknown; i?: unknown; v?: unknown; t?: unknown; d?: unknown; m?: unknown };
    if (payload.k === "r") {
      if (typeof payload.i === "string" && typeof payload.v === "object" && payload.v !== null && !Array.isArray(payload.v)) {
        try { host.__nexReply?.(payload.i, payload.v as Reply); } catch { /* ignore */ }
      }
    } else if (payload.k === "e") {
      if (typeof payload.i === "string" && typeof payload.t === "string" && (payload.d === undefined || typeof payload.d === "string")) {
        try { host.__nexEvent?.(payload.i, payload.t, payload.d ?? ""); } catch { /* ignore */ }
      }
    } else if (payload.k === "s") {
      if (typeof payload.i === "string" && typeof payload.t === "string" && (payload.d === undefined || typeof payload.d === "string")) {
        try { host.__nexStream?.(payload.i, payload.t, payload.d ?? ""); } catch { /* ignore */ }
      }
    } else if (payload.k === "b" && Array.isArray(payload.m)) {
      for (const item of payload.m) {
        if (!Array.isArray(item) || item.length !== 4) continue;
        const [kind, id, type, data] = item;
        if (typeof kind !== "string" || typeof id !== "string" || typeof type !== "string" || typeof data !== "string") continue;
        try {
          if (kind === "e") host.__nexEvent?.(id, type, data);
          else if (kind === "s") host.__nexStream?.(id, type, data);
        } catch { /* ignore */ }
      }
    }
  };
  const native: NativeWorkspace = {
    request: (...args) => send('request', args, { pendingId: args[0] }),
    action: (...args) => send('action', args, { pendingId: args[0] }),
    subscribe: (id, query) => send('subscribe', query === undefined ? [id] : [id, query], { subscribeId: id }),
    unsubscribe: (...args) => send('unsubscribe', args),
    streamOpen: (...args) => send('streamOpen', args, { streamId: args[0] }),
    streamText: (...args) => send('streamText', args),
    streamBinary: (...args) => send('streamBinary', args),
    streamClose: (...args) => send('streamClose', args),
  };
  // Only send the current menu state. Never queue past selections or send selected text.
  let messageMenuVisible = false;
  const syncMessageMenu = () => {
    if (!port) return;
    try { send("messageMenu", [messageMenuVisible ? "1" : "0"]); } catch { /* Replayed on reattach. */ }
  };
  window.addEventListener("nex-android-message-menu", event => {
    const visible = (event as CustomEvent).detail === true;
    if (messageMenuVisible === visible) return;
    messageMenuVisible = visible;
    syncMessageMenu();
  });
  window.addEventListener('message', event => {
    if (event.source !== null || event.data !== 'nex-workspace-port' || (event.ports.length !== 1 && event.ports.length !== 2)) return;
    const [next, control] = event.ports;
    if (!next || next === port) return;
    recoveryPort?.close();
    recoveryPort = control;
    const recovering = hadPort;
    clearRecoveryTimer();
    const alreadyNotified = new Set(notifiedErrorStreams);
    notifiedErrorStreams.clear();
    if (port) detachPort(port, false);
    const toResubscribe = recovering
      ? [...streams.values()].filter((stream) => stream.readyState !== 2 && !stream.queuedSubscribe)
      : [];
    port = next;
    hadPort = true;
    next.onmessageerror = () => { if (port === next) detachPort(next); };
    next.onmessage = (incoming) => {
      if (port === next) dispatchNative(incoming.data);
    };
    if (messageMenuVisible) syncMessageMenu();
    while (queued.length > 0 && port === next) {
      const item = queued[0];
      try {
        next.postMessage(item.message);
        queued.shift();
        if (item.pendingId) {
          const entry = pending.get(item.pendingId);
          if (entry) entry.sent = true;
        }
        if (item.subscribeId) {
          const stream = streams.get(item.subscribeId);
          if (stream) stream.queuedSubscribe = false;
        }
        if (item.streamId) {
          const socket = sockets.get(item.streamId);
          if (socket) socket.queuedOpen = false;
        }
      } catch {
        detachPort(next);
        return;
      }
    }
    for (const stream of toResubscribe) {
      if (port !== next || stream.readyState === 2 || streams.get(stream.id) !== stream) continue;
      if (!alreadyNotified.has(stream.id)) {
        try { stream.dispatchEvent(new Event("error")); } catch { /* ignore */ }
      }
      if (port !== next || stream.readyState === 2 || streams.get(stream.id) !== stream || stream.queuedSubscribe) continue;
      try {
        if (stream.query) native.subscribe(stream.id, stream.query); else native.subscribe(stream.id);
      } catch {
        break;
      }
    }
  });
  let sequence = 0;
  function call(invoke: (id: string) => void, signal?: AbortSignal | null): Promise<Reply> {
    const id = String(++sequence);
    const abort = () => {
      const entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (!entry.sent) {
        const index = queued.findIndex(item => item.pendingId === id);
        if (index >= 0) queued.splice(index, 1);
      }
      entry.reject(new DOMException("The operation was aborted.", "AbortError"));
    };
    const result = new Promise<Reply>((resolve, reject) => {
      pending.set(id, { resolve, reject, sent: false });
      if (signal?.aborted) { abort(); return; }
      signal?.addEventListener("abort", abort, { once: true });
      try { invoke(id); } catch (error) { pending.delete(id); reject(error); }
    });
    return signal ? result.finally(() => signal.removeEventListener("abort", abort)) : result;
  }
  host.__nexReply = (id, reply) => {
    const request = pending.get(id); if (!request) return;
    pending.delete(id);
    if (reply.error) request.reject(new Error(reply.error)); else request.resolve(reply);
  };
  const action = async (name: string, value = "") => (await call((id) => native.action(id, name, value))).value;
  window.fetch = async (input, init) => {
    const url = new URL(input instanceof Request ? input.url : String(input), location.origin);
    if (url.origin !== location.origin || !url.pathname.startsWith("/api/")) throw new Error("不支持的请求地址");
    const method = (init?.method ?? (input instanceof Request ? input.method : "GET")).toUpperCase();
    const read = method === "GET" || method === "HEAD";
    const signal = init?.signal !== undefined ? init.signal : input instanceof Request ? input.signal : undefined;
    let body = init?.body ?? (input instanceof Request && !read ? await input.text() : "");
    if (body instanceof Blob && method === "POST" && (url.pathname === "/api/cli-agents/images" || url.pathname === "/api/cli-agents/attach")) {
      const isMedia = url.pathname === "/api/cli-agents/images";
      const isImageOnly = isMedia && body.type.startsWith("image/");
      const maxBytes = isMedia ? (isImageOnly ? 5 * 1024 * 1024 : 25 * 1024 * 1024) : 8 * 1024 * 1024;
      if (body.size <= 0) throw new Error("空文件无法上传");
      if (body.size > maxBytes) throw new Error(isMedia ? (isImageOnly ? "图片不能超过 5 MB" : "视频不能超过 25 MB") : "附件不能超过 8 MB");
      body = toBase64(new Uint8Array(await body.arrayBuffer()));
    }
    if (body && typeof body !== "string") throw new Error("不支持的请求格式");
    const reply = await call((id) => native.request(id, url.pathname + url.search, method, String(body ?? "")), read ? signal : undefined);
    if (reply.binary && reply.mime) return new Response(fromBase64(reply.binary), { status: reply.status ?? 200, headers: { "Content-Type": reply.mime } });
    return new Response(reply.body ?? "", { status: reply.status ?? 200, headers: { "Content-Type": "application/json" } });
  };
  class NativeEvents extends EventTarget {
    readonly id = String(++sequence);
    readonly url: string;
    readonly query: string;
    readonly withCredentials = false;
    readyState = 0;
    queuedSubscribe = false;
    onerror: ((event: Event) => void) | null = null;
    onopen: ((event: Event) => void) | null = null;
    onmessage: ((event: MessageEvent) => void) | null = null;
    constructor(url: string | URL) {
      super(); this.url = String(url);
      const events = new URL(this.url, location.origin);
      if (events.origin !== location.origin || events.pathname !== "/api/events") throw new Error("不支持的事件地址");
      this.query = events.search;
      streams.set(this.id, this);
      try {
        if (this.query) native.subscribe(this.id, this.query); else native.subscribe(this.id);
      } catch (error) {
        this.readyState = 2;
        streams.delete(this.id);
        throw error;
      }
    }
    close() { this.readyState = 2; this.queuedSubscribe = false; streams.delete(this.id); native.unsubscribe(this.id); }
    dispatchEvent(event: Event) {
      if (event.type === "open") { this.readyState = 1; this.onopen?.(event); }
      if (event.type === "error") { this.readyState = 0; this.onerror?.(event); }
      if (event.type === "message") this.onmessage?.(event as MessageEvent);
      return super.dispatchEvent(event);
    }
  }
  host.__nexEvent = (id, event, data) => streams.get(id)?.dispatchEvent(new MessageEvent(event, { data }));
  Object.defineProperty(window, "EventSource", { value: NativeEvents });
  // The Agent mode WebSocket. The page cannot open one (no connect-src, no Authorization
  // header), so the app holds it: text frames cross as strings, binary frames as base64.
  // The app never reconnects; it reports the close code and CliStream reconnects. Like
  // WebSocket it takes `string | Uint8Array` and delivers binary as ArrayBuffer, but a
  // close() made by the page is silent (no close event) because CliStream detaches first.
  class NativeStreamSocket implements SocketLike {
    readonly id = String(++sequence);
    binaryType = "arraybuffer";
    readyState = 0;
    queuedOpen = false;
    onopen: SocketLike["onopen"] = null;
    onmessage: SocketLike["onmessage"] = null;
    onclose: SocketLike["onclose"] = null;
    onerror: SocketLike["onerror"] = null;
    constructor(dictation = false) {
      sockets.set(this.id, this);
      if (dictation) send("dictationOpen", [this.id], { streamId: this.id });
      else native.streamOpen(this.id);
    }
    send(data: string | Uint8Array) {
      if (this.readyState !== 1) throw new Error("连接未就绪");
      if (typeof data === "string") native.streamText(this.id, data); else native.streamBinary(this.id, toBase64(data));
    }
    close(code = 1000) {
      if (this.readyState >= 2) return;
      this.readyState = 3; sockets.delete(this.id); native.streamClose(this.id, String(code));
    }
    receive(type: string, data: string) {
      if (this.readyState >= 2) return;
      if (type === "open") { this.readyState = 1; this.onopen?.({}); }
      else if (type === "text") this.onmessage?.({ data });
      else if (type === "binary") this.onmessage?.({ data: fromBase64(data) });
      else if (type === "close") { this.readyState = 3; sockets.delete(this.id); this.onclose?.({ code: Number(data) || 1006 }); }
    }
  }
  host.__nexStream = (id, type, data) => sockets.get(id)?.receive(type, data);
  Object.defineProperty(navigator, "clipboard", { value: { writeText: (text: string) => action("copy", text) } });
  host.nex = {
    mode: "client", platform: "android",
    openExternal: (url: string) => action("external", url),
    coreOrigin: () => action("coreOrigin") as Promise<string>,
    forgetLogin: () => action("forget"), disconnect: () => action("forget"),
    deviceState: async () => ({ available: false }),
    saveFile: (name: string, content: string) => action("save", JSON.stringify({ name, content })),
    saveTranscriptPdf: (content: string) => action("saveTranscriptPdf", content),
    downloadAttachment: (url: string, name: string) => action("download", JSON.stringify({ url, name })),
    copyImage: (payload: { url?: string; base64?: string; mime?: string; name?: string }) => action("copyImage", JSON.stringify(payload)),
    minimize: () => action("background"),
    workspaceReady: () => action("ready"),
    setActiveView: (view: { kind: "bot"; id: string } | { kind: "cli"; key: string } | { kind: "none" }) => action("activeView", JSON.stringify(view)),
    setCliNotifyPreference: (enabled: boolean) => action("cliNotifyPreference", enabled ? "1" : "0"),
    notificationState: () => action("notificationState"),
    setNotificationRules: (rules: unknown) => action("setNotificationRules", JSON.stringify(rules)),
    openNotificationSettings: () => action("openNotificationSettings"),
    ensureMicrophone: () => action("ensureMicrophone") as Promise<string>,
    recentPhotos: (requestPermission = true) =>
      action("recentPhotos", JSON.stringify({ requestPermission })) as Promise<{
        permission: "granted" | "limited" | "denied";
        items: Array<{ id: string; name: string; mime: string; width: number; height: number; size: number; thumbUrl: string }>;
      }>,
    openPhotoSettings: () => action("openPhotoSettings"),
    readPhotos: (ids: string[], original: boolean) =>
      action("readPhotos", JSON.stringify({ ids, original })) as Promise<Array<{ name: string; mime: string; base64: string }>>,
    pickGalleryPhotos: (maxCount: number, original: boolean) =>
      action("pickGalleryPhotos", JSON.stringify({ maxCount, original })) as Promise<Array<{ name: string; mime: string; base64: string }>>,
    takePhoto: (original: boolean) =>
      action("takePhoto", JSON.stringify({ original })) as Promise<Array<{ name: string; mime: string; base64: string }>>,
    phoneState: () => action("phoneState"),
    phoneSettings: () => action("phoneSettings"),
    openCliSocket: (): SocketLike => new NativeStreamSocket(),
    openDictationSocket: (): SocketLike => new NativeStreamSocket(true),
    updateState: () => action("updateState"),
    checkUpdate: () => action("checkUpdate"),
    installUpdate: () => action("installUpdate"),
    copySensitive: (text: string) => action("copySensitive", text),
    setContentProtection: (on: boolean) => action("contentProtection", on ? "1" : "0"),
    setTheme: (theme: "light" | "dark") => action("theme", theme),
    onUpdateState: (callback: (state: unknown) => void) => {
      const listener = (event: Event) => callback((event as CustomEvent).detail);
      window.addEventListener("nex-android-update", listener);
      return () => window.removeEventListener("nex-android-update", listener);
    },
  };
  document.documentElement.dataset.platform = "android";
}
