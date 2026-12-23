import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cancelCliRequest, forwardSessionRequest, installLocalUi } from "../../electron/nex-client-ui.mjs";
const tempDirs = [];
afterEach(() => {
    while (tempDirs.length) {
        rmSync(tempDirs.pop(), { recursive: true, force: true });
    }
});
describe("forwardSessionRequest", () => {
    it("buffers JSON POST bodies into a fixed-length Uint8Array with same-origin cookies", async () => {
        const fetchMock = vi.fn(async (_input, _init) => new Response('{"ok":true}', { status: 200 }));
        const payload = JSON.stringify({ key: "dev:agy:s1", text: "hi" });
        const stream = new ReadableStream({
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
                "Origin": "https://bot.nexorai.com.cn",
            },
            body: stream,
            duplex: "half",
        });
        const res = await forwardSessionRequest({ fetch: fetchMock }, req, () => "https://bot.nexorai.com.cn");
        expect(res.status).toBe(200);
        await res.text();
        expect(fetchMock).toHaveBeenCalledTimes(1);
        const [input, init] = fetchMock.mock.calls[0];
        expect(input).toBe("https://bot.nexorai.com.cn/api/cli-agents/send");
        expect(init?.bypassCustomProtocolHandlers).toBe(true);
        expect(init?.method).toBe("POST");
        expect(init?.credentials).toBe("same-origin");
        expect(init?.body).toBeInstanceOf(Uint8Array);
        expect(new TextDecoder().decode(init?.body)).toBe(payload);
        const forwardedHeaders = new Headers(init?.headers);
        expect(forwardedHeaders.get("content-type")).toBe("application/json");
        expect(forwardedHeaders.get("x-custom")).toBe("1");
        expect(forwardedHeaders.has("transfer-encoding")).toBe(false);
        expect(forwardedHeaders.has("content-length")).toBe(false);
    });
    it("omits session cookies on cross-origin same-origin-credential POST requests", async () => {
        const fetchMock = vi.fn(async (_input, _init) => new Response("ok", { status: 200 }));
        const req = new Request("https://cdn.example.com/upload", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: "{}",
            credentials: "same-origin",
        });
        await (await forwardSessionRequest({ fetch: fetchMock }, req, () => "https://bot.nexorai.com.cn")).text();
        const [, init] = fetchMock.mock.calls[0];
        expect(init?.credentials).toBe("omit");
    });
    it.each(["https://other.example", "null", undefined])("does not add Core credentials for an untrusted origin %s", async (origin) => {
        const core = "https://core.example";
        const req = new Request(core + "/api/cli-agents/send", {
            method: "POST", body: "{}", headers: { ...(origin ? { Origin: origin } : {}), Cookie: "test=1" },
        });
        const fetchMock = vi.fn(async (_input, _init) => new Response(null, { status: 204 }));
        await forwardSessionRequest({ fetch: fetchMock }, req, () => core);
        const init = fetchMock.mock.calls[0][1];
        expect(init?.credentials).toBe("omit");
        expect(new Headers(init?.headers).has("cookie")).toBe(false);
    });
    it("keeps same-origin credentials for Electron protocol.handle writes with same-origin referrer and no Origin header", async () => {
        const core = "https://bot.nexorai.com.cn";
        const req = new Request(core + "/api/bots", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: '{"name":"bot"}',
            referrer: core + "/",
        });
        const fetchMock = vi.fn(async (_input, _init) => new Response('{"id":"b1"}', { status: 200 }));
        const res = await forwardSessionRequest({ fetch: fetchMock }, req, () => core);
        expect(res.status).toBe(200);
        await res.text();
        const [, init] = fetchMock.mock.calls[0];
        expect(init?.credentials).toBe("same-origin");
    });
    it.each(["https://other.example/", ""])("omits Core credentials for untrusted or empty referrer %j without Origin header", async (referrer) => {
        const core = "https://core.example";
        const req = new Request(core + "/api/bots", {
            method: "POST",
            headers: { "Content-Type": "application/json", Cookie: "nex=secret" },
            body: "{}",
            referrer,
        });
        const fetchMock = vi.fn(async (_input, _init) => new Response(null, { status: 401 }));
        await forwardSessionRequest({ fetch: fetchMock }, req, () => core);
        const [, init] = fetchMock.mock.calls[0];
        expect(init?.credentials).toBe("omit");
        expect(new Headers(init?.headers).has("cookie")).toBe(false);
    });
    it.each([undefined, "3"])("streams past the byte cap without losing the prefix, Content-Length=%s", async (length) => {
        const core = "https://core.example";
        const bytes = 4 * 1024 * 1024;
        const req = new Request(core + "/api/cli-agents/attach", {
            method: "POST", headers: { "Content-Type": "text/plain", ...(length ? { "Content-Length": length } : {}) },
            body: new ReadableStream({
                start(output) {
                    output.enqueue(new Uint8Array(bytes).fill(65));
                    output.enqueue(new Uint8Array([66]));
                    output.enqueue(new Uint8Array([67]));
                    output.close();
                },
            }), duplex: "half",
        });
        const fetchMock = vi.fn(async (_input, init) => {
            expect(init?.body).toBeInstanceOf(ReadableStream);
            expect(new Headers(init?.headers).has("content-length")).toBe(false);
            const forwarded = new Uint8Array(await new Response(init?.body).arrayBuffer());
            expect(forwarded.length).toBe(bytes + 2);
            expect(forwarded.slice(-3)).toEqual(new Uint8Array([65, 66, 67]));
            return new Response(null, { status: 204 });
        });
        await forwardSessionRequest({ fetch: fetchMock }, req, () => core);
        expect(fetchMock).toHaveBeenCalledTimes(1);
    });
    it("propagates renderer IPC cancellation before headers even without a protocol signal", async () => {
        const origin = "https://core.example";
        const token = crypto.randomUUID();
        const req = new Request(origin + "/api/cli-agents/items", { headers: { "X-Nex-Cli-Request": token } });
        const fetchMock = vi.fn((_input, init) => new Promise((_, reject) => {
            init?.signal?.addEventListener("abort", () => reject(init.signal?.reason), { once: true });
        }));
        const result = forwardSessionRequest({ fetch: fetchMock }, req, () => origin);
        const init = fetchMock.mock.calls[0][1];
        expect(new Headers(init?.headers).has("x-nex-cli-request")).toBe(false);
        cancelCliRequest(token, "https://other.example");
        expect(init?.signal?.aborted).toBe(false);
        cancelCliRequest(token, origin);
        await expect(result).rejects.toMatchObject({ name: "AbortError" });
        expect(req.signal.aborted).toBe(false);
    });
    it("expires a stalled response body in the main process and releases its reader", async () => {
        vi.useFakeTimers();
        try {
            const cancel = vi.fn();
            const core = "https://core.example";
            const fetch = vi.fn(async () => new Response(new ReadableStream({ cancel }), { headers: { "content-type": "application/json" } }));
            const response = await forwardSessionRequest({ fetch }, new Request(core + "/api/cli-agents/items"), () => core);
            const read = response.text().catch(error => error);
            await vi.advanceTimersByTimeAsync(35_000);
            expect(await read).toMatchObject({ name: "AbortError" });
            expect(cancel).toHaveBeenCalledOnce();
            expect(vi.getTimerCount()).toBe(0);
        }
        finally {
            vi.useRealTimers();
        }
    });
    it("streams large binary uploads directly without buffering", async () => {
        const fetchMock = vi.fn(async (_input, _init) => new Response('{"path":"/api/cli-agents/images/1"}', { status: 200 }));
        const req = new Request("https://bot.nexorai.com.cn/api/cli-agents/images?key=k&name=v.mp4", {
            method: "POST",
            headers: { "Content-Type": "video/mp4", "Content-Length": String(10 * 1024 * 1024) },
            body: new Uint8Array([0, 1, 2, 3]),
        });
        await (await forwardSessionRequest({ fetch: fetchMock }, req, () => "https://bot.nexorai.com.cn")).text();
        const [input, init] = fetchMock.mock.calls[0];
        expect(input).toBe(req);
        expect(init?.bypassCustomProtocolHandlers).toBe(true);
        expect(init?.signal).toBeInstanceOf(AbortSignal);
    });
    it("aborts upstream fetch and cancels upstream stream when an SSE consumer closes", async () => {
        let upstreamSignal;
        let upstreamCancelled = false;
        const upstreamBody = new ReadableStream({
            start(controller) {
                controller.enqueue(new TextEncoder().encode("event: change\ndata: {}\n\n"));
            },
            cancel() {
                upstreamCancelled = true;
            },
        });
        const fetchMock = vi.fn(async (_input, init) => {
            upstreamSignal = init?.signal ?? undefined;
            return new Response(upstreamBody, {
                status: 200,
                headers: { "Content-Type": "text/event-stream; charset=utf-8", "Cache-Control": "no-store" },
            });
        });
        const res = await forwardSessionRequest({ fetch: fetchMock }, new Request("https://bot.nexorai.com.cn/api/events?incremental=1"), () => "https://bot.nexorai.com.cn");
        const reader = res.body.getReader();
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
        writeFileSync(path.join(dir, "html-preview.html"), "<html><head></head><body>preview</body></html>", "utf8");
        writeFileSync(path.join(dir, "assets", "app.js"), "console.log(1);", "utf8");
        const handlers = new Map();
        const fetchMock = vi.fn(async (_input, _init) => new Response('{"ok":true}', { status: 200 }));
        const installed = installLocalUi({
            fetch: fetchMock,
            protocol: { handle: (scheme, handler) => { handlers.set(scheme, handler); } },
        }, dir, () => "https://bot.nexorai.com.cn");
        expect(installed).toBe(true);
        const httpsHandler = handlers.get("https");
        const htmlRes = await httpsHandler(new Request("https://bot.nexorai.com.cn/"));
        expect(htmlRes.headers.get("referrer-policy")).toBe("same-origin");
        expect(await htmlRes.text()).toContain('nexbot-ui-source');
        const previewRes = await httpsHandler(new Request("https://bot.nexorai.com.cn/html-preview.html"));
        expect(previewRes.headers.get("referrer-policy")).toBe("no-referrer");
        expect(previewRes.headers.get("content-security-policy")).toContain("sandbox allow-scripts");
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
        await apiRes.text();
        expect(fetchMock).toHaveBeenCalledTimes(1);
        expect(fetchMock.mock.calls[0][1]?.bypassCustomProtocolHandlers).toBe(true);
    });
});
