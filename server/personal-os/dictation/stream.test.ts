import { on, once } from "node:events";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { expect, it, vi } from "vitest";
import { WebSocket } from "ws";
import { DICTATION_PATH, type DictationEvent } from "../../../shared/dictation.ts";
import type { DictationProvider } from "./provider.ts";
import { DictationStream } from "./stream.ts";

async function withRecording(provider: DictationProvider | undefined, run: (socket: WebSocket, next: () => Promise<DictationEvent>) => Promise<void>, sessionLifetime = 86_400_000) {
  const stream = new DictationStream({
    hostAllowed: host => !!host && host.startsWith("127.0.0.1:"),
    originFor: host => "http://" + host,
    session: token => token === "fixture" ? { ok: true, sessionId: "fixture-session", expiresAt: Date.now() + sessionLifetime } : { ok: false, status: 401 },
  }, provider);
  const server = createServer();
  server.on("upgrade", stream.handleUpgrade);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const { port } = server.address() as AddressInfo;
  const socket = new WebSocket(`ws://127.0.0.1:${port}${DICTATION_PATH}`, { headers: { authorization: "Bearer fixture" } });
  const messages = on(socket, "message");
  const next = async () => {
    const { value } = await messages.next();
    return JSON.parse(value![0].toString()) as DictationEvent;
  };
  try { await once(socket, "open"); await run(socket, next); }
  finally {
    await messages.return?.();
    socket.terminate();
    stream.close();
    await new Promise<void>(resolve => server.close(() => resolve()));
  }
}

it("runs dictation through an injected recognizer with replacement snapshots and a single final draft", async () => {
  const write = vi.fn(), close = vi.fn();
  const pcm = Buffer.from([1, 0, 2, 0]);
  await withRecording({ open(events) {
    queueMicrotask(() => events.ready());
    return {
      write(input) { write(input); events.transcript("礼拜", false); },
      finish() { events.transcript("礼拜三。", true); },
      close,
    };
  } }, async (socket, next) => {
    socket.send(JSON.stringify({ type: "start", version: 1 }));
    expect(await next()).toEqual({ type: "ready" });
    socket.send(pcm);
    expect(await next()).toEqual({ type: "transcript", text: "礼拜", final: false });
    socket.send(JSON.stringify({ type: "stop" }));
    expect(await next()).toEqual({ type: "transcript", text: "礼拜三。", final: true });
    expect(write).toHaveBeenCalledExactlyOnceWith(pcm);
    expect(close).toHaveBeenCalledTimes(1);
  });
});

it("refuses unsupported client versions before opening a provider", async () => {
  const open = vi.fn<DictationProvider["open"]>();
  await withRecording({ open }, async (socket, next) => {
    socket.send(JSON.stringify({ type: "start", version: 2 }));
    expect(await next()).toEqual({ type: "error", code: "invalid" });
    expect(open).not.toHaveBeenCalled();
  });
});

it("reports an unconfigured backend through the same protocol", async () => {
  await withRecording(undefined, async (socket, next) => {
    socket.send(JSON.stringify({ type: "start", version: 1 }));
    expect(await next()).toEqual({ type: "error", code: "unavailable" });
  });
});

it("ends a dictation connection at the locally stored session expiry", async () => {
  await withRecording(undefined, async (_socket, next) => {
    expect(await next()).toEqual({ type: "error", code: "unauthorized" });
  }, 100);
});

it("cancels the upstream session even when its connection is still pending", async () => {
  const close = vi.fn(), finish = vi.fn();
  await withRecording({ open: () => ({ close, finish, write: vi.fn() }) }, async socket => {
    const closed = once(socket, "close");
    socket.send(JSON.stringify({ type: "start", version: 1 }));
    socket.send(JSON.stringify({ type: "cancel" }));
    await closed;
    expect(close).toHaveBeenCalledTimes(1);
    expect(finish).not.toHaveBeenCalled();
  });
});
