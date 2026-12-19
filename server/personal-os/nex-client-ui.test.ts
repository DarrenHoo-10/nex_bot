import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { forwardSessionRequest, installLocalUi, type SessionFetchInit } from "../../electron/nex-client-ui.mjs";

const tempDirs: string[] = [];

afterEach(() => {
  while (tempDirs.length) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("forwardSessionRequest", () => {
  it("buffers JSON POST bodies into a fixed-length Uint8Array with same-origin cookies", async () => {
    const fetchMock = vi.fn(async (_input: string | Request, _init?: SessionFetchInit) => new Response('{"ok":true}', { status: 200 }));
    const payload = JSON.stringify({ key: "dev:agy:s1", text: "hi" });
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new TextEncoder().encode(payload));
        controller.close();
      },
    });
    const req = new Request("https://bot.nexorai.com.cn/api/cli-agents/send", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "Transfer-Encoding": "chunked",
        "X-Custom": "1",
      },
      body: stream,
      duplex: "half",
    } as RequestInit);

    const res = await forwardSessionRequest({ fetch: fetchMock }, req, () => "https://bot.nexorai.com.cn");
    expect(res.status).toBe(200);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [input, init] = fetchMock.mock.calls[0]!;
    expect(input).toBe("https://bot.nexorai.com.cn/api/cli-agents/send");
    expect(init?.bypassCustomProtocolHandlers).toBe(true);
    expect(init?.method).toBe("POST");
    expect(init?.credentials).toBe("include");
    expect(init?.body).toBeInstanceOf(Uint8Array);
    expect(new TextDecoder().decode(init?.body as Uint8Array)).toBe(payload);
    const forwardedHeaders = new Headers(init?.headers);
    expect(forwardedHeaders.get("content-type")).toBe("application/json");
    expect(forwardedHeaders.get("x-custom")).toBe("1");
    expect(forwardedHeaders.has("transfer-encoding")).toBe(false);
    expect(forwardedHeaders.has("content-length")).toBe(false);
  });

  it("omits session cookies on cross-origin same-origin-credential POST requests", async () => {
    const fetchMock = vi.fn(async (_input: string | Request, _init?: SessionFetchInit) => new Response("ok", { status: 200 }));
    const req = new Request("https://cdn.example.com/upload", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: "{}",
      credentials: "same-origin",
    });

    await forwardSessionRequest({ fetch: fetchMock }, req, () => "https://bot.nexorai.com.cn");
    const [, init] = fetchMock.mock.calls[0]!;
    expect(init?.credentials).toBe("omit");
  });

  it("streams large binary uploads directly without buffering", async () => {
    const fetchMock = vi.fn(async (_input: string | Request, _init?: SessionFetchInit) => new Response('{"path":"/api/cli-agents/images/1"}', { status: 200 }));
    const req = new Request("https://bot.nexorai.com.cn/api/cli-agents/images?key=k&name=v.mp4", {
      method: "POST",
      headers: { "Content-Type": "video/mp4", "Content-Length": String(10 * 1024 * 1024) },
      body: new Uint8Array([0, 1, 2, 3]),
    });

    await forwardSessionRequest({ fetch: fetchMock }, req, () => "https://bot.nexorai.com.cn");
    const [input, init] = fetchMock.mock.calls[0]!;
    expect(input).toBe(req);
    expect(init?.bypassCustomProtocolHandlers).toBe(true);
    expect(init?.signal).toBeInstanceOf(AbortSignal);
  });

  it("aborts upstream fetch and cancels upstream stream when an SSE consumer closes", async () => {
    let upstreamSignal: AbortSignal | undefined;
    let upstreamCancelled = false;
    const upstreamBody = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new TextEncoder().encode("event: change\ndata: {}\n\n"));
      },
      cancel() {
        upstreamCancelled = true;
      },
    });
    const fetchMock = vi.fn(async (_input: string | Request, init?: SessionFetchInit) => {
      upstreamSignal = init?.signal ?? undefined;
      return new Response(upstreamBody, {
        status: 200,
        headers: { "Content-Type": "text/event-stream; charset=utf-8", "Cache-Control": "no-store" },
      });
    });

    const res = await forwardSessionRequest(
      { fetch: fetchMock },
      new Request("https://bot.nexorai.com.cn/api/events?incremental=1"),
      () => "https://bot.nexorai.com.cn",
    );
    const reader = res.body!.getReader();
    const first = await reader.read();
    expect(first.done).toBe(false);
    expect(upstreamSignal?.aborted).toBe(false);

    await reader.cancel("closed");
    expect(upstreamSignal?.aborted).toBe(true);
    expect(upstreamCancelled).toBe(true);
  });
});

describe("installLocalUi", () => {
  it("serves bundled static files on GET/HEAD and forwards API requests via bypass", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nex-client-ui-"));
    tempDirs.push(dir);
    mkdirSync(path.join(dir, "assets"), { recursive: true });
    writeFileSync(path.join(dir, "index.html"), "<html><head></head><body>ok</body></html>", "utf8");
    writeFileSync(path.join(dir, "assets", "app.js"), "console.log(1);", "utf8");

    const handlers = new Map<string, (req: Request) => Response | Promise<Response>>();
    const fetchMock = vi.fn(async (_input: string | Request, _init?: SessionFetchInit) => new Response('{"ok":true}', { status: 200 }));
    const installed = installLocalUi(
      {
        fetch: fetchMock,
        protocol: { handle: (scheme, handler) => { handlers.set(scheme, handler); } },
      },
      dir,
      () => "https://bot.nexorai.com.cn",
    );
    expect(installed).toBe(true);
    const httpsHandler = handlers.get("https")!;

    const htmlRes = await httpsHandler(new Request("https://bot.nexorai.com.cn/"));
    expect(await htmlRes.text()).toContain('nexbot-ui-source');
    const headRes = await httpsHandler(new Request("https://bot.nexorai.com.cn/assets/app.js", { method: "HEAD" }));
    expect(headRes.status).toBe(200);
    expect(headRes.headers.get("content-length")).toBe(String(Buffer.byteLength("console.log(1);")));
    expect(await headRes.text()).toBe("");
    expect(fetchMock).not.toHaveBeenCalled();

    const apiRes = await httpsHandler(new Request("https://bot.nexorai.com.cn/api/cli-agents/send", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: '{"key":"a:b:c","text":"hi"}',
    }));
    expect(apiRes.status).toBe(200);
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]![1]?.bypassCustomProtocolHandlers).toBe(true);
  });
});
