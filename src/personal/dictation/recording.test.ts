import { afterEach, expect, it, vi } from "vitest";
import { DictationAudioCache } from "./audio-context";
import { DictationRecording } from "./recording";

const cleanups: (() => void)[] = [];
afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function gate() {
  let resolve!: () => void;
  const promise = new Promise<void>(done => { resolve = done; });
  return { promise, resolve };
}

function fixture(permission = Promise.resolve(), processor = Promise.resolve()) {
  const contexts: AudioFixture[] = [], nodes: NodeFixture[] = [], sockets: SocketFixture[] = [];
  const stopTrack = vi.fn(), addModule = vi.fn(() => processor);
  class AudioFixture {
    state = "suspended";
    audioWorklet = { addModule };
    constructor() { contexts.push(this); }
    async resume() { this.state = "running"; }
    async suspend() { this.state = "suspended"; }
    async close() { this.state = "closed"; }
    createMediaStreamSource() { return { connect: vi.fn(), disconnect: vi.fn() }; }
  }
  class NodeFixture {
    port = { onmessage: null as null | ((event: { data: string | ArrayBuffer }) => void), postMessage: vi.fn(), close: vi.fn() };
    connect = vi.fn();
    disconnect = vi.fn();
    constructor() { nodes.push(this); }
    emit(data: string | ArrayBuffer) { this.port.onmessage?.({ data }); }
  }
  class SocketFixture {
    readyState = 0;
    onopen?: () => void;
    onmessage?: (event: { data: string }) => void;
    send = vi.fn();
    open() { this.readyState = 1; this.onopen?.(); }
    close() { this.readyState = 3; }
    emit(value: object) { this.onmessage?.({ data: JSON.stringify(value) }); }
  }
  vi.stubGlobal("AudioContext", AudioFixture);
  vi.stubGlobal("AudioWorkletNode", NodeFixture);
  vi.stubGlobal("document", { hidden: false });
  vi.stubGlobal("window", { AudioWorkletNode: NodeFixture, nex: { platform: "android", openDictationSocket() {
    const socket = new SocketFixture(); sockets.push(socket); return socket;
  } } });
  vi.stubGlobal("navigator", { mediaDevices: { async getUserMedia() {
    await permission;
    const tracks = [{ stop: stopTrack }];
    return { getTracks: () => tracks, getAudioTracks: () => tracks };
  } } });
  const cache = new DictationAudioCache(), holds: DictationRecording[] = [];
  cleanups.push(() => { for (const hold of holds) hold.cancel(); cache.clear(); });
  function hold() {
    const done = vi.fn();
    const listening = vi.fn();
    const ready = vi.fn();
    const preview = vi.fn();
    const recording = new DictationRecording({ done, listening, ready, preview, level: vi.fn() }, cache);
    holds.push(recording);
    return { recording, done, listening, ready, preview };
  }
  return { hold, contexts, nodes, sockets, stopTrack, addModule, cache };
}

it("overlaps the socket upgrade with processor setup only after the microphone is granted", async () => {
  const permission = gate(), processor = gate();
  const f = fixture(permission.promise, processor.promise);
  const active = f.hold();
  const started = active.recording.start();
  expect(active.recording.awaitingPermission).toBe(true);
  expect(active.listening).not.toHaveBeenCalled();
  expect(f.sockets).toHaveLength(0);
  permission.resolve();
  await vi.waitFor(() => expect(f.sockets).toHaveLength(1));
  expect(active.recording.awaitingPermission).toBe(false);
  f.sockets[0].open();
  expect(f.nodes).toHaveLength(0);
  expect(f.sockets[0].send).not.toHaveBeenCalled();
  processor.resolve();
  await started;
  expect(active.listening).toHaveBeenCalledOnce();
  expect(f.sockets[0].send).toHaveBeenCalledExactlyOnceWith(JSON.stringify({ type: "start", version: 1 }));
});

it("flushes a short hold before the socket opens and reuses only the suspended context for the next hold", async () => {
  const f = fixture(), first = f.hold();
  await first.recording.start();
  const pcm = new Int16Array([1, -1]);
  f.nodes[0].emit(pcm.buffer);
  first.recording.stop();
  f.nodes[0].emit("flushed");
  expect(f.stopTrack).toHaveBeenCalledOnce();
  expect(f.nodes[0].port.close).toHaveBeenCalledOnce();
  expect(f.contexts[0].state).toBe("suspended");
  const socket = f.sockets[0];
  socket.open();
  socket.emit({ type: "ready" });
  expect(first.ready).toHaveBeenCalledOnce();
  expect(socket.send.mock.calls.map(([message]) => message)).toEqual([
    JSON.stringify({ type: "start", version: 1 }), new Uint8Array(pcm.buffer), JSON.stringify({ type: "stop" }),
  ]);
  socket.emit({ type: "transcript", text: "草", final: false });
  expect(first.preview).toHaveBeenCalledExactlyOnceWith("草");
  expect(first.done).not.toHaveBeenCalled();
  socket.emit({ type: "transcript", text: "草稿", final: true });
  expect(first.done).toHaveBeenCalledWith("草稿", undefined);

  const second = f.hold();
  await second.recording.start();
  expect(f.contexts).toHaveLength(1);
  expect(f.addModule).toHaveBeenCalledOnce();
  expect(f.nodes).toHaveLength(2);
  second.recording.stop();
  f.nodes[1].emit("flushed");
  expect(f.stopTrack).toHaveBeenCalledTimes(2);
  f.cache.clear();
  expect(f.contexts[0].state).toBe("closed");
});

it("releases a late microphone grant without opening a socket after cancellation", async () => {
  const permission = gate(), f = fixture(permission.promise), { recording } = f.hold();
  const started = recording.start();
  recording.cancel();
  permission.resolve();
  await started;
  expect(f.stopTrack).toHaveBeenCalledOnce();
  expect(f.contexts[0].state).toBe("closed");
  expect(f.sockets).toHaveLength(0);
});

it("does not request audio after a timed-out Android permission check replies", async () => {
  vi.useFakeTimers();
  const permission = gate(), f = fixture();
  Object.assign((window as unknown as { nex: object }).nex, { ensureMicrophone: async () => { await permission.promise; return "granted"; } });
  const active = f.hold();
  const started = active.recording.start();
  await vi.advanceTimersByTimeAsync(8_000);
  expect(active.done).toHaveBeenCalledExactlyOnceWith("", "麦克风启动超时，请重新按住说话");
  permission.resolve();
  await started;
  expect(f.sockets).toHaveLength(0);
  expect(f.stopTrack).not.toHaveBeenCalled();
});

it("stops a late device grant after a startup timeout and lets the next hold acquire the mic", async () => {
  vi.useFakeTimers();
  const device = gate(), f = fixture(device.promise);
  const ensure = vi.fn().mockResolvedValue("granted");
  Object.assign((window as unknown as { nex: object }).nex, { ensureMicrophone: ensure });
  const first = f.hold();
  const start = first.recording.start();
  await vi.advanceTimersByTimeAsync(1);
  expect(first.recording.awaitingPermission).toBe(false);
  await vi.advanceTimersByTimeAsync(8_000);
  expect(first.done).toHaveBeenCalledExactlyOnceWith("", "麦克风启动超时，请重新按住说话");
  expect(f.contexts[0].state).toBe("closed");
  device.resolve();
  await start;
  expect(f.stopTrack).toHaveBeenCalledOnce();
  expect(f.sockets).toHaveLength(0);
  const next = f.hold();
  await next.recording.start();
  expect(next.listening).toHaveBeenCalledOnce();
});

it("disarms the startup timeout on the first audio frame even in silence", async () => {
  vi.useFakeTimers();
  const f = fixture(), active = f.hold();
  await active.recording.start();
  f.sockets[0].open();
  f.sockets[0].emit({ type: "ready" });
  f.nodes[0].emit(new Int16Array(320).buffer);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(active.done).not.toHaveBeenCalled();
  expect(f.stopTrack).not.toHaveBeenCalled();
});

it("releases a stalled audio processor even when the speech socket is ready", async () => {
  vi.useFakeTimers();
  const f = fixture(), active = f.hold();
  await active.recording.start();
  f.sockets[0].open();
  f.sockets[0].emit({ type: "ready" });
  await vi.advanceTimersByTimeAsync(8_000);
  expect(active.done).toHaveBeenCalledExactlyOnceWith("", "麦克风未返回音频，请重试");
  expect(f.stopTrack).toHaveBeenCalledOnce();
  expect(f.sockets[0].readyState).toBe(3);
});

it("reports release before the mic opens and never starts listening after release", async () => {
  const device = gate(), f = fixture(device.promise), active = f.hold();
  const started = active.recording.start();
  active.recording.stop();
  expect(active.done).toHaveBeenCalledExactlyOnceWith("", "麦克风尚未就绪，请重新按住说话");
  device.resolve();
  await started;
  expect(active.listening).not.toHaveBeenCalled();
  expect(f.stopTrack).toHaveBeenCalledOnce();
  expect(f.sockets).toHaveLength(0);
});

it("requests Android native microphone permission before getUserMedia and surfaces settings redirect", async () => {
  const ensureMicrophone = vi.fn<() => Promise<string>>().mockResolvedValueOnce("settings").mockResolvedValueOnce("granted");
  const getUserMedia = vi.fn(async () => {
    const tracks = [{ stop: vi.fn() }];
    return { getTracks: () => tracks, getAudioTracks: () => tracks };
  });
  const f = fixture();
  (window as unknown as { nex: { ensureMicrophone: typeof ensureMicrophone } }).nex.ensureMicrophone = ensureMicrophone;
  (navigator as unknown as { mediaDevices: { getUserMedia: typeof getUserMedia } }).mediaDevices.getUserMedia = getUserMedia;

  const blocked = f.hold();
  await blocked.recording.start();
  expect(ensureMicrophone).toHaveBeenCalledTimes(1);
  expect(getUserMedia).not.toHaveBeenCalled();
  expect(blocked.done).toHaveBeenCalledWith("", "请在系统设置中允许 NexBot 使用麦克风");

  const allowed = f.hold();
  await allowed.recording.start();
  expect(ensureMicrophone).toHaveBeenCalledTimes(2);
  expect(getUserMedia).toHaveBeenCalledOnce();
  expect(allowed.listening).toHaveBeenCalledOnce();

  // Subsequent holds reuse granted state without awaiting the bridge again, preserving user activation.
  allowed.recording.cancel();
  const second = f.hold();
  await second.recording.start();
  expect(ensureMicrophone).toHaveBeenCalledTimes(2);
  expect(getUserMedia).toHaveBeenCalledTimes(2);
  second.recording.cancel();

  // If permission is later revoked, NotAllowedError clears the cache and re-checks via ensureMicrophone.
  getUserMedia.mockRejectedValueOnce(new DOMException("", "NotAllowedError"));
  ensureMicrophone.mockResolvedValueOnce("granted");
  const recovered = f.hold();
  await recovered.recording.start();
  expect(ensureMicrophone).toHaveBeenCalledTimes(3);
  expect(recovered.listening).toHaveBeenCalledOnce();
});

it("explains device errors without treating them as missing permission", async () => {
  const f = fixture();
  (navigator as unknown as { mediaDevices: { getUserMedia: () => Promise<never> } }).mediaDevices.getUserMedia =
    async () => { throw new DOMException("", "NotReadableError"); };
  const active = f.hold();
  await active.recording.start();
  expect(active.done).toHaveBeenCalledWith("", "无法启动麦克风，请检查是否被其他应用占用");
});
