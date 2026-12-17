import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMPUTER_STREAM_PATH,
  PREVIEW_MAX_JPEG_BYTES,
  VIEWER_FRAME_HEADER_BYTES,
  VIEWER_FRAME_KIND,
  encodeViewerFrame,
} from "../../../shared/computer-preview";
import { CLOSE_TRY_AGAIN, CLOSE_UNAUTHORIZED } from "./state";
import {
  ComputerPreviewStream,
  PING_INTERVAL_MS,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  SILENCE_TIMEOUT_MS,
  computerStreamUrl,
  isComputerPreviewSupported,
  parseViewerMessage,
  reconnectDelay,
  type ComputerPreviewStreamEvent,
  type SessionCheckResult,
  type SocketLike,
  type StreamTimers,
} from "./stream";

function makeJpeg(width: number, height: number, tag = 0, totalBytes?: number): Uint8Array {
  const header = [
    0xff, 0xd8,
    0xff, 0xc0, 0x00, 0x0b, 0x08,
    (height >> 8) & 0xff, height & 0xff,
    (width >> 8) & 0xff, width & 0xff,
    0x01, 0x01, 0x11, 0x00,
    0xff, 0xfe, 0x00, 0x03, tag & 0xff,
    0xff, 0xd9,
  ];
  const size = totalBytes ?? header.length;
  const out = new Uint8Array(size);
  out.set(header);
  if (size > header.length) {
    out[header.length - 2] = 0;
    out[header.length - 1] = 0;
    out[size - 2] = 0xff;
    out[size - 1] = 0xd9;
  }
  return out;
}

function makeRawFrame(seq: number, width: number, height: number, capturedAt: number, jpeg: Uint8Array): Uint8Array {
  const out = new Uint8Array(VIEWER_FRAME_HEADER_BYTES + jpeg.byteLength);
  const view = new DataView(out.buffer);
  view.setUint8(0, VIEWER_FRAME_KIND);
  view.setUint32(1, seq, true);
  view.setUint16(5, width, true);
  view.setUint16(7, height, true);
  view.setFloat64(9, capturedAt, true);
  out.set(jpeg, VIEWER_FRAME_HEADER_BYTES);
  return out;
}

class FakeSocket implements SocketLike {
  binaryType = "blob";
  readyState = 0;
  onopen: SocketLike["onopen"] = null;
  onmessage: SocketLike["onmessage"] = null;
  onclose: SocketLike["onclose"] = null;
  onerror: SocketLike["onerror"] = null;
  sent: string[] = [];
  closed: { code?: number; reason?: string } | undefined;

  send(data: string) {
    this.sent.push(data);
  }
  close(code?: number, reason?: string) {
    this.closed = { code, reason };
    this.readyState = 3;
  }
  open() {
    this.readyState = 1;
    this.onopen?.({});
  }
  receive(data: unknown) {
    this.onmessage?.({ data });
  }
  drop(code = 1006) {
    this.readyState = 3;
    this.onclose?.({ code });
  }
  json() {
    return this.sent.map((entry) => JSON.parse(entry));
  }
}

let sockets: FakeSocket[];
let urls: string[];
let stream: ComputerPreviewStream;
let events: ComputerPreviewStreamEvent[];

function make(
  options: {
    taskId?: string;
    url?: string;
    random?: number;
    shouldReconnect?: () => boolean;
    timers?: StreamTimers;
    checkSession?: () => Promise<SessionCheckResult>;
  } = {},
) {
  stream = new ComputerPreviewStream({
    taskId: options.taskId ?? "task-1",
    url: options.url ?? "wss://core.test/api/computer/stream?taskId=task-1",
    createSocket: (url) => {
      urls.push(url);
      const socket = new FakeSocket();
      sockets.push(socket);
      return socket;
    },
    random: () => options.random ?? 0,
    shouldReconnect: options.shouldReconnect,
    timers: options.timers,
    checkSession: options.checkSession,
  });
  events = [];
  stream.on((event) => events.push(event));
}

const last = () => sockets[sockets.length - 1]!;
const phases = () =>
  events
    .filter((event): event is Extract<ComputerPreviewStreamEvent, { type: "link" }> => event.type === "link")
    .map((event) => event.phase);

beforeEach(() => {
  vi.useFakeTimers();
  sockets = [];
  urls = [];
  make();
});

afterEach(() => {
  stream.stop();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe("computerStreamUrl & platform support", () => {
  it("builds ws/wss URLs with encoded taskId", () => {
    expect(computerStreamUrl("task/42?x=1", { protocol: "https:", host: "core.example.test" })).toBe(
      `wss://core.example.test${COMPUTER_STREAM_PATH}?taskId=task%2F42%3Fx%3D1`,
    );
    expect(computerStreamUrl("t1", { protocol: "http:", host: "127.0.0.1:8799" })).toBe(
      `ws://127.0.0.1:8799${COMPUTER_STREAM_PATH}?taskId=t1`,
    );
  });

  it("hides preview on Android WebView and allows desktop/web browsers", () => {
    vi.stubGlobal("window", { nex: { platform: "android" } });
    expect(isComputerPreviewSupported()).toBe(false);
    vi.stubGlobal("window", { nex: { platform: "win32" } });
    expect(isComputerPreviewSupported()).toBe(true);
    vi.stubGlobal("window", {});
    expect(isComputerPreviewSupported()).toBe(true);
  });
});

describe("reconnectDelay", () => {
  it("doubles from 0.5s to 5s with <= 15% jitter clamped to [500, 5000]", () => {
    expect([0, 1, 2, 3, 4, 5].map((attempt) => reconnectDelay(attempt, 0))).toEqual([
      500, 1000, 2000, 4000, 5000, 5000,
    ]);
    expect(reconnectDelay(0, 1)).toBe(575);
    expect(reconnectDelay(1, 1)).toBe(1150);
    expect(reconnectDelay(4, 1)).toBe(RECONNECT_MAX_MS);
    expect(reconnectDelay(0, -1)).toBe(RECONNECT_MIN_MS);
  });
});

describe("ping and silence timeout", () => {
  it("sets arraybuffer binaryType and sends only ping every 15s", () => {
    stream.start();
    expect(last().binaryType).toBe("arraybuffer");
    last().open();
    expect(phases()).toEqual(["connecting", "open"]);

    vi.advanceTimersByTime(PING_INTERVAL_MS - 1);
    expect(last().sent).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(last().json()).toEqual([{ type: "ping" }]);

    last().receive(JSON.stringify({ type: "pong" }));
    vi.advanceTimersByTime(PING_INTERVAL_MS);
    expect(last().json()).toEqual([{ type: "ping" }, { type: "ping" }]);
  });

  it("disconnects and reconnects after 35s of silence, and resets silence timer on inbound traffic", () => {
    stream.start();
    last().open();

    // 20s 时收到一条消息（例如 pong）重置 35s 计时
    vi.advanceTimersByTime(20_000);
    last().receive(JSON.stringify({ type: "pong" }));
    expect(sockets).toHaveLength(1);

    // 再过 34.999s 仍保持连接
    vi.advanceTimersByTime(SILENCE_TIMEOUT_MS - 1);
    expect(sockets).toHaveLength(1);
    expect(stream.phase).toBe("open");

    // 到达 35s 静默后主动关闭并进入重连
    vi.advanceTimersByTime(1);
    expect(sockets[0]!.closed?.code).toBe(4000);
    expect(stream.phase).toBe("reconnecting");

    vi.advanceTimersByTime(RECONNECT_MIN_MS);
    expect(sockets).toHaveLength(2);
  });
});

describe("reconnect backoff and terminal stop conditions", () => {
  it("backs off exponentially and resets after receiving a message", () => {
    stream.start();
    last().drop();
    expect(stream.phase).toBe("reconnecting");
    vi.advanceTimersByTime(499);
    expect(sockets).toHaveLength(1);
    vi.advanceTimersByTime(1);
    expect(sockets).toHaveLength(2);

    // 第二次断开等待 1000ms
    last().drop();
    vi.advanceTimersByTime(999);
    expect(sockets).toHaveLength(2);
    vi.advanceTimersByTime(1);
    expect(sockets).toHaveLength(3);

    // 第三次断开等待 2000ms
    last().drop();
    vi.advanceTimersByTime(1999);
    expect(sockets).toHaveLength(3);
    vi.advanceTimersByTime(1);
    expect(sockets).toHaveLength(4);

    // 连接成功并收到消息后，退避重置回 500ms
    last().open();
    last().receive(JSON.stringify({ type: "tick", capturedAt: 1000 }));
    last().drop();
    vi.advanceTimersByTime(500);
    expect(sockets).toHaveLength(5);
  });

  it("stops reconnecting after state.status === ended", () => {
    stream.start();
    last().open();
    last().receive(JSON.stringify({ type: "state", taskId: "task-1", status: "ended", reason: "finished" }));
    expect(stream.ended).toBe(true);
    expect(stream.phase).toBe("closed");
    expect(last().closed?.code).toBe(1000);

    vi.advanceTimersByTime(60_000);
    expect(sockets).toHaveLength(1);
  });

  it("stops reconnecting after close code 4401", () => {
    stream.start();
    last().open();
    last().drop(CLOSE_UNAUTHORIZED);
    expect(events.at(-1)).toEqual({ type: "link", phase: "closed", code: CLOSE_UNAUTHORIZED });
    expect(stream.phase).toBe("closed");

    vi.advanceTimersByTime(60_000);
    expect(sockets).toHaveLength(1);
  });

  it("emits reconnecting with code 1013 on temporary reauth drop and reconnects", () => {
    stream.start();
    last().open();
    last().drop(CLOSE_TRY_AGAIN);
    expect(events.at(-1)).toEqual({ type: "link", phase: "reconnecting", code: CLOSE_TRY_AGAIN });
    expect(stream.phase).toBe("reconnecting");
    expect(stream.ended).toBe(false);

    vi.advanceTimersByTime(RECONNECT_MIN_MS);
    expect(sockets).toHaveLength(2);
  });

  it("checks session on handshake 1006, stops on unauthorized, and reconnects otherwise", async () => {
    const checkUnauthorized = vi.fn<() => Promise<SessionCheckResult>>().mockResolvedValue("unauthorized");
    make({ checkSession: checkUnauthorized });
    stream.start();
    last().drop(1006);
    expect(checkUnauthorized).toHaveBeenCalledTimes(1);
    await Promise.resolve();
    expect(events.at(-1)).toEqual({ type: "link", phase: "closed", code: CLOSE_UNAUTHORIZED });
    expect(stream.phase).toBe("closed");
    vi.advanceTimersByTime(60_000);
    expect(sockets).toHaveLength(1);

    const checkOk = vi.fn<() => Promise<SessionCheckResult>>().mockResolvedValue("ok");
    make({ checkSession: checkOk });
    sockets = [];
    stream.start();
    last().drop(1006);
    await Promise.resolve();
    vi.advanceTimersByTime(RECONNECT_MIN_MS);
    expect(sockets).toHaveLength(2);

    // 握手已成功后发生 1006 不再调用 checkSession
    last().open();
    last().drop(1006);
    expect(checkOk).toHaveBeenCalledTimes(1);
  });
});

describe("binary frame decoding and message filtering", () => {
  it("decodes valid binary viewer frames and ignores invalid payloads", () => {
    stream.start();
    last().open();
    const jpeg = makeJpeg(640, 420, 1);
    const encoded = encodeViewerFrame({
      seq: 7,
      width: 640,
      height: 420,
      capturedAt: 1_797_392_565_123,
      jpeg,
    });

    // 无效 kind 字节被静默忽略，过短的 0x21 帧触发 frame_invalid
    last().receive(new Uint8Array([0x99, 1, 2, 3, 4]).buffer);
    expect(events.filter((event) => event.type === "frame_invalid")).toHaveLength(0);
    last().receive(new Uint8Array(17).fill(VIEWER_FRAME_KIND).buffer);
    expect(events.filter((event) => event.type === "frame_invalid")).toHaveLength(1);
    // 合法 ArrayBuffer 帧正常解码
    last().receive(encoded.buffer.slice(encoded.byteOffset, encoded.byteOffset + encoded.byteLength));
    // 合法 Uint8Array 视图也正常解码
    last().receive(encoded);

    const frames = events.filter(
      (event): event is Extract<ComputerPreviewStreamEvent, { type: "frame" }> => event.type === "frame",
    );
    expect(frames).toHaveLength(2);
    expect(frames[0]!.frame.seq).toBe(7);
    expect(frames[0]!.frame.width).toBe(640);
    expect(frames[0]!.frame.height).toBe(420);
    expect([...frames[0]!.frame.jpeg]).toEqual([...jpeg]);
  });

  it("enforces PREVIEW_MAX_JPEG_BYTES (1.5 MB) and flags oversized, non-finite, or mismatched frames as invalid", () => {
    stream.start();
    last().open();

    // 刚好等于 PREVIEW_MAX_JPEG_BYTES 的帧允许通过
    const exactFrame = encodeViewerFrame({
      seq: 10,
      width: 960,
      height: 600,
      capturedAt: 1_797_392_565_500,
      jpeg: makeJpeg(960, 600, 0, PREVIEW_MAX_JPEG_BYTES),
    });
    // 超出 1 字节的帧必须被直接丢弃并上报 frame_invalid
    const oversizedFrame = makeRawFrame(11, 960, 600, 1_797_392_565_600, new Uint8Array(PREVIEW_MAX_JPEG_BYTES + 1));
    // 非有限时间戳的帧必须被丢弃并上报 frame_invalid
    const nanTsFrame = makeRawFrame(12, 640, 420, Number.NaN, makeJpeg(640, 420, 2));
    // SOF 尺寸与头部不一致的帧必须被丢弃并上报 frame_invalid
    const mismatchFrame = makeRawFrame(13, 640, 420, 1_797_392_565_700, makeJpeg(320, 240, 3));

    last().receive(oversizedFrame);
    last().receive(nanTsFrame);
    last().receive(mismatchFrame);
    last().receive(exactFrame);

    const frames = events.filter(
      (event): event is Extract<ComputerPreviewStreamEvent, { type: "frame" }> => event.type === "frame",
    );
    expect(frames).toHaveLength(1);
    expect(frames[0]!.frame.seq).toBe(10);
    expect(frames[0]!.frame.jpeg.byteLength).toBe(PREVIEW_MAX_JPEG_BYTES);
    expect(events.filter((event) => event.type === "frame_invalid")).toHaveLength(3);
  });

  it("parses normalized devicePlatform and sends resync only while open", () => {
    expect(parseViewerMessage({ type: "state", taskId: "t1", status: "live", devicePlatform: "Windows" })).toEqual({
      type: "state",
      taskId: "t1",
      status: "live",
      devicePlatform: "windows",
    });
    expect(parseViewerMessage({ type: "state", taskId: "t1", status: "live", devicePlatform: "plan9" })).toEqual({
      type: "state",
      taskId: "t1",
      status: "live",
    });

    stream.start();
    expect(stream.requestResync()).toBe(false);
    last().open();
    expect(stream.requestResync()).toBe(true);
    expect(last().json()).toEqual([{ type: "resync" }]);
    stream.stop();
    expect(stream.requestResync()).toBe(false);
  });

  it("ignores unknown or malformed JSON messages and normalizes step fields", () => {
    stream.start();
    last().open();
    last().receive("not valid json");
    last().receive(JSON.stringify({ type: "mystery", foo: 1 }));
    last().receive(JSON.stringify({ type: "state", taskId: "t1", status: "bogus" }));
    last().receive(JSON.stringify({ type: "tick", capturedAt: "bad" }));
    last().receive(
      JSON.stringify({
        type: "step",
        callId: "c1",
        text: "未来状态",
        status: "future_state",
        at: 100,
        pointer: { x: 0.4, y: 0.6 },
      }),
    );
    last().receive(
      JSON.stringify({
        type: "step",
        callId: "c2",
        text: "非法坐标",
        status: "done",
        at: 200,
        pointer: { x: -0.1, y: 2 },
      }),
    );

    const messages = events.filter(
      (event): event is Extract<ComputerPreviewStreamEvent, { type: "message" }> => event.type === "message",
    );
    expect(messages).toEqual([
      {
        type: "message",
        message: {
          type: "step",
          callId: "c1",
          text: "未来状态",
          status: "unknown",
          at: 100,
          pointer: { x: 0.4, y: 0.6 },
        },
      },
      {
        type: "message",
        message: {
          type: "step",
          callId: "c2",
          text: "非法坐标",
          status: "done",
          at: 200,
        },
      },
    ]);
    expect(parseViewerMessage(null)).toBeNull();
  });

  it("supports custom injected timers", () => {
    const timeouts: Array<{ id: number; fn: () => void; ms: number; cleared: boolean }> = [];
    const intervals: Array<{ id: number; fn: () => void; ms: number; cleared: boolean }> = [];
    let nextId = 1;
    const customTimers: StreamTimers = {
      setTimeout: (fn, ms) => {
        const entry = { id: nextId++, fn, ms, cleared: false };
        timeouts.push(entry);
        return entry;
      },
      clearTimeout: (handle) => {
        (handle as { cleared: boolean }).cleared = true;
      },
      setInterval: (fn, ms) => {
        const entry = { id: nextId++, fn, ms, cleared: false };
        intervals.push(entry);
        return entry;
      },
      clearInterval: (handle) => {
        (handle as { cleared: boolean }).cleared = true;
      },
    };

    make({ timers: customTimers });
    stream.start();
    last().open();

    expect(intervals).toHaveLength(1);
    expect(intervals[0]!.ms).toBe(PING_INTERVAL_MS);
    expect(timeouts).toHaveLength(1);
    expect(timeouts[0]!.ms).toBe(SILENCE_TIMEOUT_MS);

    intervals[0]!.fn();
    expect(last().json()).toEqual([{ type: "ping" }]);

    stream.stop();
    expect(intervals[0]!.cleared).toBe(true);
    expect(timeouts[0]!.cleared).toBe(true);
  });
});
