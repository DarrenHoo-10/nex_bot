import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { installAndroidBridge } from "./android-bridge";
import {
  reconcileAndroidNotifyPreference,
  setAndroidNotificationsEnabled,
  supportsUnifiedAndroidNotifications,
} from "./cli-agents/notifications";

let host: Record<string, any>;
let connectNative: () => void;
let sendFromNative: (payload: unknown) => void;
let native: Record<"request" | "action" | "messageMenu" | "subscribe" | "unsubscribe" | "streamOpen" | "streamText" | "streamBinary" | "streamClose", ReturnType<typeof vi.fn>>;
beforeEach(() => {
  native = { request: vi.fn(), action: vi.fn(), messageMenu: vi.fn(), subscribe: vi.fn(), unsubscribe: vi.fn(), streamOpen: vi.fn(), streamText: vi.fn(), streamBinary: vi.fn(), streamClose: vi.fn() };
  const events = new EventTarget();
  host = { addEventListener: events.addEventListener.bind(events), dispatchEvent: events.dispatchEvent.bind(events) };
  vi.stubGlobal("window", host);
  vi.stubGlobal("location", { origin: "https://fixture.nexbot.invalid" });
  vi.stubGlobal("document", { documentElement: { dataset: {} } });
  vi.stubGlobal("navigator", {});
  installAndroidBridge();
  const port: { postMessage: (text: string) => void; onmessage?: (event: MessageEvent) => void } = {
    postMessage: (text: string) => { const { method, args } = JSON.parse(text); (native[method as keyof typeof native] as (...args: string[]) => unknown)(...args); },
  };
  sendFromNative = (payload: unknown) => { port.onmessage?.(new MessageEvent("message", { data: JSON.stringify(payload) })); };
  const handshake = new MessageEvent('message', { data: 'nex-workspace-port' });
  Object.defineProperty(handshake, 'ports', { value: [port] });
  connectNative = () => host.dispatchEvent(handshake);
});
it('ignores a child-frame port before the native handshake and queues requests', async () => {
  const forged = vi.fn();
  const event = new MessageEvent('message', { data: 'nex-workspace-port' });
  Object.defineProperties(event, { source: { value: {} }, ports: { value: [{ postMessage: forged }] } });
  host.dispatchEvent(event);
  const result = host.nex.saveFile('example.txt', 'fixture');
  expect(native.action).not.toHaveBeenCalled();
  connectNative();
  const id = native.action.mock.calls[0][0]; host.__nexReply(id, { value: true }); await result;
  expect(forged).not.toHaveBeenCalled();
  expect(host.NexAndroid).toBeUndefined();
});
afterEach(() => vi.unstubAllGlobals());

it("only sends current message menu visibility, including after the native port is replaced", () => {
  const show = (detail: boolean) => host.dispatchEvent(new CustomEvent("nex-android-message-menu", { detail }));
  show(true);
  show(false);
  connectNative();
  expect(native.messageMenu).not.toHaveBeenCalled();
  show(true);
  show(true);
  expect(native.messageMenu.mock.calls).toEqual([["1"]]);

  const postMessage = vi.fn();
  const handshake = new MessageEvent("message", { data: "nex-workspace-port" });
  Object.defineProperty(handshake, "ports", { value: [{ postMessage }] });
  host.dispatchEvent(handshake);
  show(false);
  expect(postMessage.mock.calls.map(([raw]) => JSON.parse(raw))).toEqual([
    { method: "messageMenu", args: ["1"] },
    { method: "messageMenu", args: ["0"] },
  ]);
});

it("drops pre-aborted and queued reads before handshake without dropping their neighbours", async () => {
  const controller = new AbortController();
  const first = host.fetch("/api/first");
  const read = host.fetch("/api/old", { signal: controller.signal });
  const last = host.fetch("/api/last");
  controller.abort();
  await expect(read).rejects.toMatchObject({ name: "AbortError" });
  await expect(host.fetch("/api/other", { method: "HEAD", signal: controller.signal })).rejects.toMatchObject({ name: "AbortError" });
  connectNative();
  expect(native.request.mock.calls.map(([, path]) => path)).toEqual(["/api/first", "/api/last"]);
  for (const [id] of native.request.mock.calls) host.__nexReply(id, { status: 200 });
  await Promise.all([first, last]);
});

it("aborts a sent Request, ignores its late reply and removes abort listeners on settlement", async () => {
  connectNative();
  const controller = new AbortController();
  const request = new Request(location.origin + "/api/state", { signal: controller.signal });
  const remove = vi.spyOn(request.signal, "removeEventListener");
  const read = host.fetch(request);
  const [id] = native.request.mock.calls[0];
  controller.abort();
  await expect(read).rejects.toMatchObject({ name: "AbortError" });
  expect(remove).toHaveBeenCalledWith("abort", expect.any(Function));
  const next = new AbortController();
  const removeNext = vi.spyOn(next.signal, "removeEventListener");
  const current = host.fetch(request, { signal: next.signal });
  sendFromNative({ k: "r", i: id, v: { body: "stale" } });
  sendFromNative({ k: "r", i: native.request.mock.calls[1][0], v: { body: "fresh" } });
  expect(await (await current).text()).toBe("fresh");
  expect(removeNext).toHaveBeenCalledWith("abort", expect.any(Function));
});

it("keeps queued and sent writes live when a shared signal is aborted", async () => {
  const controller = new AbortController();
  const queued = host.fetch("/api/config", { method: "POST", body: "{}", signal: controller.signal });
  controller.abort();
  connectNative();
  const second = new AbortController();
  const sent = host.fetch("/api/config", { method: "PUT", body: "{}", signal: second.signal });
  second.abort();
  expect(native.request.mock.calls.map(([, , method]) => method)).toEqual(["POST", "PUT"]);
  for (const [id] of native.request.mock.calls) host.__nexReply(id, { status: 200, body: "{}" });
  expect((await queued).ok).toBe(true);
  expect((await sent).ok).toBe(true);
});

it("sends settings JSON to the native transport and preserves conflict errors", async () => {
  connectNative();
  const result = host.fetch("/api/config", { method: "POST", body: '{"model":"test"}' });
  const [id, path, method, body] = native.request.mock.calls[0];
  expect([path, method, body]).toEqual(["/api/config", "POST", '{"model":"test"}']);
  host.__nexReply(id, { status: 409, body: '{"error":"版本冲突"}' });
  const response = await result;
  expect(response.ok).toBe(false);
  expect(await response.json()).toEqual({ error: "版本冲突" });
});
it("relays a NexAgent image as bytes through the Android bridge", async () => {
  connectNative();
  const path = "/api/cli-agents/images?key=device%3Aclaude%3Asession";
  const blob = new Blob([new Uint8Array([137, 80, 78, 71])], { type: "image/png" });
  const pending = host.fetch(path, { method: "POST", body: blob });
  await vi.waitFor(() => expect(native.request).toHaveBeenCalledTimes(1));
  const [id, route, method, body] = native.request.mock.calls[0];
  expect([route, method, body]).toEqual([path, "POST", "iVBORw=="]);
  host.__nexReply(id, { status: 200, body: '{"path":"/api/cli-agents/images/12345678-0000-4000-8000-000000000000"}' });
  expect((await pending).ok).toBe(true);
  const attachPath = "/api/cli-agents/attach?key=device%3Aclaude%3Asession&name=notes.txt";
  const attachBlob = new Blob([new Uint8Array([104, 105])], { type: "text/plain" });
  const attachPending = host.fetch(attachPath, { method: "POST", body: attachBlob });
  await vi.waitFor(() => expect(native.request).toHaveBeenCalledTimes(2));
  const attachId = native.request.mock.calls[1][0];
  const [, attachRoute, attachMethod, attachBody] = native.request.mock.calls[1];
  expect([attachRoute, attachMethod, attachBody]).toEqual([attachPath, "POST", "aGk="]);
  host.__nexReply(attachId, { status: 200, body: '{"path":"/tmp/notes.txt"}' });
  expect((await attachPending).ok).toBe(true);
  const videoBlob = new Blob([new Uint8Array([0, 0, 0, 16, 0x66, 0x74, 0x79, 0x70])], { type: "video/mp4" });
  const videoPending = host.fetch(path, { method: "POST", body: videoBlob });
  await vi.waitFor(() => expect(native.request).toHaveBeenCalledTimes(3));
  const [videoId, videoRoute, videoMethod] = native.request.mock.calls[2];
  expect([videoRoute, videoMethod]).toEqual([path, "POST"]);
  host.__nexReply(videoId, { status: 200, body: '{"path":"/api/cli-agents/images/12345678-0000-4000-8000-000000000003"}' });
  expect((await videoPending).ok).toBe(true);
  await expect(host.fetch("/api/config", { method: "POST", body: blob })).rejects.toThrow();
});

it("keeps authenticated preview bytes intact for the local cache", async () => {
  connectNative();
  const path = "/api/attachments/image-1?preview=1";
  const pending = host.fetch(path);
  const [id, route, method] = native.request.mock.calls[0];
  expect([route, method]).toEqual([path, "GET"]);
  host.__nexReply(id, { status: 200, binary: "iVBORw==", mime: "image/png" });
  const response = await pending;
  expect(response.headers.get("content-type")).toBe("image/png");
  expect([...new Uint8Array(await response.arrayBuffer())]).toEqual([137, 80, 78, 71]);
});

it("does not forward off-origin requests or arbitrary bodies", async () => {
  connectNative();
  await expect(host.fetch("https://elsewhere.test/api/state")).rejects.toThrow();
  await expect(host.fetch("/api/config", { method: "POST", body: new FormData() })).rejects.toThrow();
  expect(native.request).not.toHaveBeenCalled();
});
it("preserves remembered approval and scoped revocation through native transport", async () => {
  connectNative();
  for (const [path, payload] of [
    ["/api/approvals", { id: "a1", hash: "fixture-hash", allow: true, remember: true }],
    ["/api/approvals/revoke", { id: "r1", botId: "b1" }],
  ] as const) {
    const result = host.fetch(path, { method: "POST", body: JSON.stringify(payload) });
    const [id, actualPath, method, body] = native.request.mock.calls.at(-1)!;
    expect([actualPath, method, JSON.parse(body)]).toEqual([path, "POST", payload]);
    host.__nexReply(id, { status: 200, body: '{"ok":true}' });
    expect(await (await result).json()).toEqual({ ok: true });
  }
});
it("dispatches SSE changes and unsubscribes on close", () => {
  connectNative();
  const stream = new host.EventSource("/api/events");
  const listener = vi.fn(); stream.addEventListener("change", listener);
  const id = native.subscribe.mock.calls[0][0];
  host.__nexEvent(id, "change", '{"cursor":9}');
  expect(listener.mock.calls[0][0].data).toBe('{"cursor":9}');
  stream.close();
  host.__nexEvent(id, "change", "{}");
  expect(listener).toHaveBeenCalledTimes(1);
  expect(native.unsubscribe).toHaveBeenCalledWith(id);
});
it("delegates export and clipboard without exposing a session token", async () => {
  connectNative();
  const result = host.nex.saveFile("对话.md", "# 对话");
  const [id, action, value] = native.action.mock.calls[0];
  expect(action).toBe("save"); expect(JSON.parse(value)).toEqual({ name: "对话.md", content: "# 对话" });
  host.__nexReply(id, { value: true }); await result;
  const copyImg = host.nex.copyImage({ url: "/api/attachments/img-1", name: "截图.png" });
  const [copyId, copyAction, copyValue] = native.action.mock.calls[1];
  expect(copyAction).toBe("copyImage");
  expect(JSON.parse(copyValue)).toEqual({ url: "/api/attachments/img-1", name: "截图.png" });
  host.__nexReply(copyId, { value: true }); await copyImg;
  expect(host.nex.token).toBeUndefined();
  expect(await host.nex.deviceState()).toEqual({ available: false });
});

it("opens Google authorization through the native browser and preserves failure for retry", async () => {
  connectNative();
  const url = "https://accounts.google.com/o/oauth2/v2/auth?state=synthetic";
  const pending = host.nex.openExternal(url);
  const [id, action, value] = native.action.mock.calls[0];
  expect([action, value]).toEqual(["external", url]);
  const failure = expect(pending).rejects.toThrow("无法打开浏览器，请重试");
  host.__nexReply(id, { error: "无法打开浏览器，请重试" });
  await failure;
  const retry = host.nex.openExternal(url);
  host.__nexReply(native.action.mock.calls[1][0], { value: true });
  await retry;
});

it("routes Gmail OAuth over native authenticated transport without browser cookies", async () => {
  connectNative();
  for (const [path, method, body] of [
    ["/api/connectors/oauth/start", "POST", '{"provider":"gmail"}'],
    ["/api/connectors/oauth/status?id=synthetic", "GET", ""],
    ["/api/connectors/oauth/cancel", "POST", '{"id":"synthetic"}'],
  ]) {
    const pending = host.fetch(path, { method, ...(body ? { body } : {}) });
    const [id, route, verb, content] = native.request.mock.calls.at(-1)!;
    expect([route, verb, content]).toEqual([path, method, body]);
    host.__nexReply(id, { status: 200, body: '{"ok":true}' });
    expect((await pending).ok).toBe(true);
  }
});

interface Handlers { onopen: ((e: unknown) => void) | null; onmessage: ((e: { data: unknown }) => void) | null; onclose: ((e: { code: number }) => void) | null }
it("relays the Agent stream over the native socket: text, binary as base64, close codes", () => {
  connectNative();
  const socket = host.nex.openCliSocket() as Handlers & { send(data: string | Uint8Array): void; close(code?: number): void; readyState: number; binaryType: string };
  const id = native.streamOpen.mock.calls[0][0];
  expect(socket.binaryType).toBe("arraybuffer");
  expect(() => socket.send("{}")).toThrow(); // not open yet, like a WebSocket
  const opened = vi.fn(), received: unknown[] = [], closed = vi.fn();
  socket.onopen = opened; socket.onmessage = (event) => received.push(event.data); socket.onclose = closed;
  host.__nexStream(id, "open", "");
  expect([opened.mock.calls.length, socket.readyState]).toEqual([1, 1]);

  host.__nexStream(id, "text", '{"type":"list"}');
  host.__nexStream(id, "binary", "AQAAAAdoaQ==");
  expect(received[0]).toBe('{"type":"list"}');
  expect(received[1]).toBeInstanceOf(ArrayBuffer);
  expect([...new Uint8Array(received[1] as ArrayBuffer)]).toEqual([1, 0, 0, 0, 7, 104, 105]);

  socket.send('{"type":"ping"}');
  socket.send(new Uint8Array([2, 0, 0, 0, 7, 104, 105]));
  expect(native.streamText).toHaveBeenCalledWith(id, '{"type":"ping"}');
  expect(native.streamBinary).toHaveBeenCalledWith(id, "AgAAAAdoaQ==");

  host.__nexStream(id, "close", "4401");
  expect(closed).toHaveBeenCalledWith({ code: 4401 });
  expect(socket.readyState).toBe(3);
  host.__nexStream(id, "text", "late");
  expect(received).toHaveLength(2);
  expect(native.streamClose).not.toHaveBeenCalled();
});

it("keeps sockets apart, closes one silently and survives large binary frames", () => {
  connectNative();
  const first = host.nex.openCliSocket(), second = host.nex.openCliSocket();
  const [a, b] = native.streamOpen.mock.calls.map((call) => call[0]);
  expect(a).not.toBe(b);
  const heard: string[] = [];
  first.onmessage = () => heard.push("first"); second.onmessage = () => heard.push("second");
  first.onclose = () => heard.push("first closed");
  host.__nexStream(a, "open", ""); host.__nexStream(b, "open", "");
  host.__nexStream(b, "text", "x");
  first.close();
  expect(native.streamClose).toHaveBeenCalledWith(a, "1000");
  host.__nexStream(a, "text", "late"); host.__nexStream(a, "close", "1006");
  expect(heard).toEqual(["second"]); // a page-side close is silent
  first.close(); // closing twice sends nothing more
  expect(native.streamClose).toHaveBeenCalledTimes(1);
  const big = new Uint8Array(200_000).map((_, index) => index % 251);
  second.send(big);
  const sent = atob(native.streamBinary.mock.calls[0][1]);
  expect(sent).toHaveLength(big.length);
  expect(sent.charCodeAt(150_000)).toBe(150_000 % 251);
});

it("queues the stream open until the native port is connected and only the Android entry gets the hook", () => {
  const socket = host.nex.openCliSocket();
  expect(native.streamOpen).not.toHaveBeenCalled();
  connectNative();
  expect(native.streamOpen).toHaveBeenCalledTimes(1);
  host.__nexStream(native.streamOpen.mock.calls[0][0], "open", "");
  expect(socket.readyState).toBe(1);
  expect(host.nex.platform).toBe("android");
  expect(host.nex.token).toBeUndefined();
});

it("exposes native microphone permission check through the workspace action channel", async () => {
  connectNative();
  const pending = host.nex.ensureMicrophone();
  const [id, action, value] = native.action.mock.calls[0];
  expect([action, value]).toEqual(["ensureMicrophone", ""]);
  host.__nexReply(id, { value: "granted" });
  expect(await pending).toBe("granted");
});

it("forwards theme updates through the existing workspace action channel and queues before handshake", async () => {
  const first = host.nex.setTheme("dark");
  expect(native.action).not.toHaveBeenCalled();
  connectNative();
  const [firstId, firstAction, firstValue] = native.action.mock.calls[0];
  expect([firstAction, firstValue]).toEqual(["theme", "dark"]);
  host.__nexReply(firstId, { value: true });
  await first;

  const second = host.nex.setTheme("light");
  const [secondId, secondAction, secondValue] = native.action.mock.calls[1];
  expect([secondAction, secondValue]).toEqual(["theme", "light"]);
  host.__nexReply(secondId, { value: true });
  await second;
});

it("dispatches replies and batched events/streams over WebMessagePort in order", async () => {
  connectNative();
  const pending = host.fetch("/api/state");
  const reqId = native.request.mock.calls[0][0];
  sendFromNative({ k: "r", i: reqId, v: { status: 200, body: '{"ok":true}' } });
  expect(await (await pending).json()).toEqual({ ok: true });

  const events = new host.EventSource("/api/events");
  const evId = native.subscribe.mock.calls[0][0];
  const deltas: string[] = [];
  events.addEventListener("delta", (e: MessageEvent) => deltas.push(e.data));

  const socket = host.nex.openCliSocket() as Handlers & { readyState: number };
  const sockId = native.streamOpen.mock.calls[0][0];
  const frames: unknown[] = [];
  socket.onmessage = (e) => frames.push(e.data);

  sendFromNative({
    k: "b",
    m: [
      ["e", evId, "delta", "a"],
      ["s", sockId, "open", ""],
      ["e", evId, "delta", "b"],
      ["s", sockId, "text", "hi"],
      ["s", sockId, "close", "1000"],
    ],
  });
  expect(deltas).toEqual(["a", "b"]);
  expect(frames).toEqual(["hi"]);
  expect(socket.readyState).toBe(3);
});

function makeMockPort(postImpl?: (text: string) => void) {
  return {
    postMessage: postImpl ? vi.fn(postImpl) : vi.fn<(text: string) => void>(),
    close: vi.fn(),
    onmessage: null as ((event: MessageEvent) => void) | null,
  };
}
function handoffPort(port: ReturnType<typeof makeMockPort>, source: unknown = null, recovery?: ReturnType<typeof makeMockPort>) {
  const event = new MessageEvent("message", { data: "nex-workspace-port" });
  Object.defineProperties(event, { source: { value: source }, ports: { value: recovery ? [port, recovery] : [port] } });
  host.dispatchEvent(event);
}
function postedMessages(port: ReturnType<typeof makeMockPort>) {
  return port.postMessage.mock.calls.map((call) => JSON.parse(call[0] as string) as { method: string; args: string[] });
}

it("rejects in-flight calls without replaying, closes live sockets with 1006, and resubscribes EventSource on replacement port", async () => {
  const first = makeMockPort();
  const second = makeMockPort();
  const forged = makeMockPort();
  handoffPort(first);

  const events = new host.EventSource("/api/events?bot=alpha");
  const received: string[] = [];
  const errors = vi.fn();
  events.addEventListener("delta", (e: MessageEvent) => received.push(e.data));
  events.onerror = errors;
  const closedEvents = new host.EventSource("/api/events?bot=closed");
  const closedErrors = vi.fn();
  closedEvents.onerror = closedErrors;
  closedEvents.close();

  const socket = host.nex.openCliSocket() as Handlers & { readyState: number };
  const socketClosed = vi.fn();
  socket.onclose = socketClosed;

  const inFlight = host.fetch("/api/messages", { method: "POST", body: '{"text":"hi"}' });
  const inFlightRejection = expect(inFlight).rejects.toThrow("连接已断开");

  const firstSent = postedMessages(first);
  const evId = firstSent[0].args[0];
  const sockId = firstSent[3].args[0];
  first.onmessage?.(new MessageEvent("message", { data: JSON.stringify({ k: "e", i: evId, t: "open", d: "" }) }));
  first.onmessage?.(new MessageEvent("message", { data: JSON.stringify({ k: "s", i: sockId, t: "open", d: "" }) }));
  expect(events.readyState).toBe(1);
  expect(socket.readyState).toBe(1);

  // A child-frame port must still be ignored after the native port is established.
  handoffPort(forged, {});
  expect(first.close).not.toHaveBeenCalled();
  expect(forged.postMessage).not.toHaveBeenCalled();
  expect(socketClosed).not.toHaveBeenCalled();

  const staleHandler = first.onmessage;
  handoffPort(second);
  expect(first.onmessage).toBeNull();
  expect(first.close).toHaveBeenCalledTimes(1);
  await inFlightRejection;
  expect(socketClosed).toHaveBeenCalledTimes(1);
  expect(socketClosed).toHaveBeenCalledWith({ code: 1006 });
  expect(socket.readyState).toBe(3);
  expect(errors).toHaveBeenCalledTimes(1);
  expect(closedErrors).not.toHaveBeenCalled();
  expect(events.readyState).toBe(0);

  // Only the live EventSource is resubscribed (preserving query); the in-flight POST is never replayed.
  expect(postedMessages(second)).toEqual([{ method: "subscribe", args: [evId, "?bot=alpha"] }]);

  // Messages arriving on the detached port handler are ignored, and same-port re-delivery is a no-op.
  staleHandler?.(new MessageEvent("message", { data: JSON.stringify({ k: "e", i: evId, t: "delta", d: "stale" }) }));
  handoffPort(second);
  expect(second.close).not.toHaveBeenCalled();
  expect(second.postMessage).toHaveBeenCalledTimes(1);

  // Once the native side re-opens the resubscribed stream on the new port, events flow again.
  second.onmessage?.(new MessageEvent("message", { data: JSON.stringify({ k: "e", i: evId, t: "open", d: "" }) }));
  second.onmessage?.(new MessageEvent("message", { data: JSON.stringify({ k: "e", i: evId, t: "delta", d: "fresh" }) }));
  expect(events.readyState).toBe(1);
  expect(received).toEqual(["fresh"]);
});

it("ignores malformed top-level payloads and isolates per-frame errors inside batches", () => {
  connectNative();
  const events = new host.EventSource("/api/events");
  const evId = native.subscribe.mock.calls[0][0] as string;
  const deltas: string[] = [];
  const revoked = vi.fn();
  events.addEventListener("delta", (e: MessageEvent) => deltas.push(e.data));
  events.addEventListener("revoked", revoked);
  events.onmessage = () => { throw new Error("event listener failed"); };

  const socket = host.nex.openCliSocket() as Handlers & { readyState: number };
  const sockId = native.streamOpen.mock.calls[0][0] as string;
  const frames: unknown[] = [];
  const closed = vi.fn();
  socket.onmessage = (e) => {
    if (e.data === "boom") throw new Error("stream listener failed");
    frames.push(e.data);
  };
  socket.onclose = closed;

  for (const invalid of [null, 42, "text", [], { k: "r", i: "1", v: null }, { k: "r", i: "1", v: [] }, { k: "b", m: "bad" }]) {
    expect(() => sendFromNative(invalid)).not.toThrow();
  }

  sendFromNative({
    k: "b",
    m: [
      null,
      "not-a-tuple",
      ["e", evId, "delta"],
      ["e", 123, "delta", "bad-id"],
      ["s", sockId, "open", ""],
      ["e", evId, "delta", "first"],
      ["e", evId, "message", "throws"],
      ["s", sockId, "binary", "!!!not-base64!!!"],
      ["s", sockId, "text", "boom"],
      ["e", evId, "revoked", "{}"],
      ["e", evId, "delta", "second"],
      ["s", sockId, "text", "after"],
      ["s", sockId, "close", "1001"],
    ],
  });

  expect(deltas).toEqual(["first", "second"]);
  expect(revoked).toHaveBeenCalledTimes(1);
  expect(frames).toEqual(["after"]);
  expect(closed).toHaveBeenCalledWith({ code: 1001 });
  expect(socket.readyState).toBe(3);
});

it("fails active work when send throws on a broken port, queues only unsent work, and recovers on re-handshake", async () => {
  let failSend = false;
  const broken = makeMockPort(() => { if (failSend) throw new Error("port closed"); });
  handoffPort(broken);

  const events = new host.EventSource("/api/events?bot=one");
  const eventsErrors = vi.fn();
  events.onerror = eventsErrors;
  const socket = host.nex.openCliSocket() as Handlers & { readyState: number };
  const socketClosed = vi.fn();
  socket.onclose = socketClosed;
  const inFlight = host.fetch("/api/messages", { method: "POST", body: '{"text":"once"}' });
  const inFlightRejection = expect(inFlight).rejects.toThrow("连接已断开");

  const initialSent = postedMessages(broken);
  const evId = initialSent[0].args[0];
  const sockId = initialSent[1].args[0];
  broken.onmessage?.(new MessageEvent("message", { data: JSON.stringify({ k: "e", i: evId, t: "open", d: "" }) }));
  broken.onmessage?.(new MessageEvent("message", { data: JSON.stringify({ k: "s", i: sockId, t: "open", d: "" }) }));

  failSend = true;
  await expect(host.nex.setTheme("dark")).rejects.toThrow("port closed");
  await inFlightRejection;
  expect(broken.close).toHaveBeenCalledTimes(1);
  expect(broken.onmessage).toBeNull();
  expect(socketClosed).toHaveBeenCalledWith({ code: 1006 });
  expect(socket.readyState).toBe(3);
  expect(events.readyState).toBe(0);

  // Calls created while disconnected remain queued (unsent) and are flushed once the new port attaches.
  const queuedCall = host.nex.setTheme("light");
  const queuedEvents = new host.EventSource("/api/events?bot=queued");
  const queuedEventsErrors = vi.fn();
  queuedEvents.onerror = queuedEventsErrors;
  const queuedSocket = host.nex.openCliSocket() as Handlers & { readyState: number };
  const queuedSocketClosed = vi.fn();
  queuedSocket.onclose = queuedSocketClosed;

  const recovered = makeMockPort();
  handoffPort(recovered);

  const recoveredSent = postedMessages(recovered);
  expect(recoveredSent).toEqual([
    { method: "action", args: [expect.any(String), "theme", "light"] },
    { method: "subscribe", args: [queuedEvents.id, "?bot=queued"] },
    { method: "streamOpen", args: [expect.any(String)] },
    { method: "subscribe", args: [evId, "?bot=one"] },
  ]);
  expect(eventsErrors).toHaveBeenCalledTimes(1);
  expect(queuedEventsErrors).not.toHaveBeenCalled();
  expect(queuedSocketClosed).not.toHaveBeenCalled();

  recovered.onmessage?.(new MessageEvent("message", { data: JSON.stringify({ k: "r", i: recoveredSent[0].args[0], v: { value: true } }) }));
  expect(await queuedCall).toBe(true);
});

it("rejects only the already-sent call when flushing a queue fails mid-way on a new port", async () => {
  const firstCall = host.nex.setTheme("dark");
  const secondCall = host.nex.setTheme("light");
  const firstRejection = expect(firstCall).rejects.toThrow("连接已断开");

  let count = 0;
  const flaky = makeMockPort(() => {
    count++;
    if (count === 2) throw new Error("port dropped");
  });
  handoffPort(flaky);
  await firstRejection;
  expect(flaky.close).toHaveBeenCalledTimes(1);

  const healthy = makeMockPort();
  handoffPort(healthy);
  const sent = postedMessages(healthy);
  expect(sent).toEqual([{ method: "action", args: [expect.any(String), "theme", "light"] }]);
  healthy.onmessage?.(new MessageEvent("message", { data: JSON.stringify({ k: "r", i: sent[0].args[0], v: { value: true } }) }));
  expect(await secondCall).toBe(true);
});

it("requests a fresh port without reloading or replaying calls after a one-sided port drop", async () => {
  vi.useFakeTimers();
  const reload = vi.fn();
  vi.stubGlobal("location", { origin: "https://fixture.nexbot.invalid", reload });
  try {
    let fail = false;
    const first = makeMockPort(() => {
      if (fail) throw new Error("port dead");
    });
    const recovery = makeMockPort();
    handoffPort(first, null, recovery);
    const openEvents = new host.EventSource("/api/events?bot=open");
    const openErrors = vi.fn();
    openEvents.onerror = openErrors;
    openEvents.dispatchEvent(new Event("open"));
    const inFlight = host.fetch("/api/config", { method: "POST", body: '{"a":1}' });
    const inFlightRejection = expect(inFlight).rejects.toThrow("连接已断开");
    fail = true;
    await expect(host.nex.setTheme("dark")).rejects.toThrow("port dead");
    await inFlightRejection;

    const queuedCall = host.nex.setTheme("light");
    const queuedRejection = expect(queuedCall).rejects.toThrow("连接已断开");
    const queuedEvents = new host.EventSource("/api/events?bot=queued");
    const queuedErrors = vi.fn();
    queuedEvents.onerror = queuedErrors;
    const queuedSocket = host.nex.openCliSocket() as Handlers & { readyState: number };
    const socketClosed = vi.fn();
    queuedSocket.onclose = socketClosed;

    expect(recovery.postMessage).toHaveBeenCalledWith("reattach");
    await vi.advanceTimersByTimeAsync(2000);
    await queuedRejection;
    expect(socketClosed).toHaveBeenCalledWith({ code: 1006 });
    expect(openErrors).toHaveBeenCalledTimes(1);
    expect(queuedErrors).toHaveBeenCalledTimes(1);
    expect(reload).not.toHaveBeenCalled();

    // Subsequent timeouts must not replace the document or duplicate stream errors.
    await vi.advanceTimersByTimeAsync(7000);
    const laterCall = host.nex.setTheme("dark");
    const laterRejection = expect(laterCall).rejects.toThrow("连接已断开");
    await vi.advanceTimersByTimeAsync(2000);
    await laterRejection;
    expect(reload).not.toHaveBeenCalled();
    expect(openErrors).toHaveBeenCalledTimes(1);
    expect(queuedErrors).toHaveBeenCalledTimes(1);

    // A late handshake still re-subscribes both live streams with original queries without re-emitting error.
    const latePort = makeMockPort();
    handoffPort(latePort);
    expect(postedMessages(latePort)).toEqual([
      { method: "subscribe", args: [openEvents.id, "?bot=open"] },
      { method: "subscribe", args: [queuedEvents.id, "?bot=queued"] },
    ]);
    expect(openErrors).toHaveBeenCalledTimes(1);
    expect(queuedErrors).toHaveBeenCalledTimes(1);
  } finally {
    vi.useRealTimers();
  }
});

it("forwards Android notification bridge actions with expected payloads", async () => {
  connectNative();
  const activeCall = host.nex.setActiveView({ kind: "cli", key: "dev1:claude:s1" });
  const prefCall = host.nex.setCliNotifyPreference(false);
  const stateCall = host.nex.notificationState();
  const settingsCall = host.nex.openNotificationSettings();
  expect(native.action).toHaveBeenCalledTimes(4);
  const [id1, name1, val1] = native.action.mock.calls[0];
  const [id2, name2, val2] = native.action.mock.calls[1];
  const [id3, name3, val3] = native.action.mock.calls[2];
  const [id4, name4, val4] = native.action.mock.calls[3];
  expect([name1, JSON.parse(val1)]).toEqual(["activeView", { kind: "cli", key: "dev1:claude:s1" }]);
  expect([name2, val2]).toEqual(["cliNotifyPreference", "0"]);
  expect([name3, val3]).toEqual(["notificationState", ""]);
  expect([name4, val4]).toEqual(["openNotificationSettings", ""]);
  host.__nexReply(id1, { value: true });
  host.__nexReply(id2, { value: true });
  host.__nexReply(id3, { value: { enabled: false, permission: true, explicit: true } });
  host.__nexReply(id4, { value: true });
  expect(await activeCall).toBe(true);
  expect(await prefCall).toBe(true);
  expect(await stateCall).toEqual({ enabled: false, permission: true, explicit: true });
  expect(await settingsCall).toBe(true);
});

it("reconciles Android notification preferences across legacy APKs, new APKs, and failed writes", async () => {
  const store = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => { store.set(key, value); },
    removeItem: (key: string) => { store.delete(key); },
  });
  connectNative();

  const replyLatestAction = (reply: { value?: unknown; error?: string }) => {
    const call = native.action.mock.calls.at(-1)!;
    host.__nexReply(call[0], reply);
    return [call[1], call[2]] as const;
  };

  expect(supportsUnifiedAndroidNotifications(undefined)).toBe(false);
  expect(supportsUnifiedAndroidNotifications({ enabled: true, permission: true })).toBe(false);
  expect(supportsUnifiedAndroidNotifications({ enabled: true, permission: true, explicit: false })).toBe(true);

  // 1. Legacy APK (no `explicit`, native `enabled: false`, localStorage unset) must still push enabled=true.
  const legacyEnable = reconcileAndroidNotifyPreference();
  expect(replyLatestAction({ value: { enabled: false, permission: true } })).toEqual(["notificationState", ""]);
  await vi.waitFor(() => expect(native.action).toHaveBeenCalledTimes(2));
  expect(replyLatestAction({ value: true })).toEqual(["cliNotifyPreference", "1"]);
  await legacyEnable;

  // 2. Legacy APK with explicit localStorage "0" pushes enabled=false.
  store.set("nexbot.cliNotify", "0");
  const legacyDisable = reconcileAndroidNotifyPreference();
  expect(replyLatestAction({ value: { enabled: true, permission: true } })).toEqual(["notificationState", ""]);
  await vi.waitFor(() => expect(native.action).toHaveBeenCalledTimes(4));
  expect(replyLatestAction({ value: true })).toEqual(["cliNotifyPreference", "0"]);
  await legacyDisable;

  // 3. Older APK where `notificationState` rejects still falls back to pushing localStorage preference.
  store.delete("nexbot.cliNotify");
  const legacyRejected = reconcileAndroidNotifyPreference();
  expect(replyLatestAction({ error: "不支持的操作" })).toEqual(["notificationState", ""]);
  await vi.waitFor(() => expect(native.action).toHaveBeenCalledTimes(6));
  expect(replyLatestAction({ value: true })).toEqual(["cliNotifyPreference", "1"]);
  await legacyRejected;

  // 4. New APK with `explicit: true` mirrors native per-account state into localStorage without overwriting native.
  store.set("nexbot.cliNotify", "1");
  const newExplicit = reconcileAndroidNotifyPreference();
  expect(replyLatestAction({ value: { enabled: false, permission: true, explicit: true } })).toEqual(["notificationState", ""]);
  await newExplicit;
  expect(native.action).toHaveBeenCalledTimes(7);
  expect(store.get("nexbot.cliNotify")).toBe("0");

  // 5. New APK with `explicit: false` and untouched localStorage does not issue redundant writes.
  store.delete("nexbot.cliNotify");
  const newUntouched = reconcileAndroidNotifyPreference();
  expect(replyLatestAction({ value: { enabled: true, permission: true, explicit: false } })).toEqual(["notificationState", ""]);
  await newUntouched;
  expect(native.action).toHaveBeenCalledTimes(8);

  // 6. New APK with `explicit: false` and legacy localStorage "0" migrates the opt-out once.
  store.set("nexbot.cliNotify", "0");
  const newMigrateOff = reconcileAndroidNotifyPreference();
  expect(replyLatestAction({ value: { enabled: true, permission: true, explicit: false } })).toEqual(["notificationState", ""]);
  await vi.waitFor(() => expect(native.action).toHaveBeenCalledTimes(10));
  expect(replyLatestAction({ value: true })).toEqual(["cliNotifyPreference", "0"]);
  await newMigrateOff;

  // 7. Failed `setAndroidNotificationsEnabled` rejects without mutating localStorage; succeeded write updates it.
  store.set("nexbot.cliNotify", "1");
  const failedWrite = setAndroidNotificationsEnabled(false);
  expect(replyLatestAction({ error: "连接已断开，请重试" })).toEqual(["cliNotifyPreference", "0"]);
  await expect(failedWrite).rejects.toThrow("连接已断开，请重试");
  expect(store.get("nexbot.cliNotify")).toBe("1");

  const okWrite = setAndroidNotificationsEnabled(false);
  expect(replyLatestAction({ value: true })).toEqual(["cliNotifyPreference", "0"]);
  await okWrite;
  expect(store.get("nexbot.cliNotify")).toBe("0");
});

it("forwards Android notification rules updates over the native bridge", async () => {
  connectNative();
  const rules = {
    attention: true,
    completion: "long" as const,
    replies: false,
    quiet: true,
    quietStart: 22 * 60,
    quietEnd: 8 * 60,
  };
  const call = host.nex.setNotificationRules(rules);
  expect(native.action).toHaveBeenCalledTimes(1);
  const [id, name, val] = native.action.mock.calls[0];
  expect(name).toBe("setNotificationRules");
  expect(JSON.parse(val)).toEqual(rules);
  host.__nexReply(id, { value: { enabled: true, permission: true, explicit: true, rules } });
  expect(await call).toEqual({ enabled: true, permission: true, explicit: true, rules });
});
