import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { afterEach, expect, it, vi } from "vitest";
import { htmlToReadableText, validateWebFetchArgs, webFetch } from "./web-fetch.ts";

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => { for (const close of cleanups.splice(0).reverse()) await close(); });

it("extracts readable text from HTML while dropping scripts and styles", () => {
  const html = `<!doctype html><html><head><title>Releases</title><style>.x{color:red}</style><script>alert(1)</script></head><body><h1>NexBot v0.2.52</h1><p>Fix &amp; improve updater.</p><div>Restart dialog added.</div></body></html>`;
  expect(htmlToReadableText(html)).toBe("Releases\nNexBot v0.2.52\nFix & improve updater.\nRestart dialog added.");
});

it("validates URL scheme, HTTP method, headers and maxChars", () => {
  expect(() => validateWebFetchArgs({ url: "file:///etc/passwd" })).toThrow(/http/);
  expect(() => validateWebFetchArgs({ url: "https://example.com", method: "TRACE" })).toThrow(/HTTP/);
  expect(() => validateWebFetchArgs({ url: "https://example.com", maxChars: 10 })).toThrow(/maxChars/);
  expect(validateWebFetchArgs({ url: "https://example.com/releases" })).toMatchObject({
    url: "https://example.com/releases", method: "GET", maxChars: 30_000,
  });
});

it("fetches JSON and HTML over HTTP, follows redirects and truncates to maxChars when private network is allowed", async () => {
  const server = createServer((req, res) => {
    if (req.url === "/redirect") { res.writeHead(302, { Location: "/release" }); res.end(); return; }
    if (req.url === "/release") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end("<html><body><h2>v0.2.52</h2><p>macOS 重启更新弹窗已修复</p></body></html>");
      return;
    }
    res.writeHead(200, { "Content-Type": "application/json" });
    res.end(JSON.stringify({ tag: "v0.2.52", notes: "x".repeat(500) }));
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  cleanups.push(() => new Promise<void>((resolve) => server.close(() => resolve())));
  const base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

  const page = await webFetch({ url: `${base}/redirect` }, undefined, undefined, { allowPrivateNetwork: true });
  expect(page).toMatchObject({ url: `${base}/release`, status: 200, ok: true, truncated: false });
  expect(page.text).toContain("v0.2.52");
  expect(page.text).toContain("macOS 重启更新弹窗已修复");

  const api = await webFetch({ url: `${base}/api`, maxChars: 120 }, undefined, undefined, { allowPrivateNetwork: true });
  expect(api).toMatchObject({ status: 200, ok: true, truncated: true });
  expect(api.text).toHaveLength(120);
});

it("blocks loopback, private IPs, DNS rebinding results and 302 redirects to loopback by default", async () => {
  const server = createServer((_req, res) => {
    res.writeHead(200, { "Content-Type": "text/plain" });
    res.end("local-secret");
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  cleanups.push(() => new Promise<void>((resolve) => server.close(() => resolve())));
  const base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

  await expect(webFetch({ url: `${base}/secret` })).rejects.toThrow(/不允许访问本机或私有网络地址/);
  await expect(webFetch({ url: "http://10.0.0.1/admin" })).rejects.toThrow(/不允许访问本机或私有网络地址/);
  await expect(webFetch({ url: "http://169.254.169.254/latest/meta-data/" })).rejects.toThrow(/不允许访问本机或私有网络地址/);
  await expect(webFetch({ url: "http://[::ffff:127.0.0.1]/admin" })).rejects.toThrow(/不允许访问本机或私有网络地址/);

  await expect(
    webFetch({ url: "https://rebind.example/test" }, undefined, undefined, {
      lookup: async () => [
        { address: "93.184.216.34", family: 4 },
        { address: "::ffff:127.0.0.1", family: 6 },
      ],
    }),
  ).rejects.toThrow(/不允许访问本机或私有网络地址/);

  const fetchStub = vi.fn<typeof fetch>().mockResolvedValueOnce(
    new Response(null, { status: 302, headers: { Location: `${base}/secret` } }),
  );
  await expect(
    webFetch({ url: "https://public.example/jump" }, undefined, undefined, { fetcher: fetchStub }),
  ).rejects.toThrow(/不允许/);
  expect(fetchStub).toHaveBeenCalledTimes(1);

  const downgradeStub = vi.fn<typeof fetch>().mockResolvedValueOnce(
    new Response(null, { status: 302, headers: { Location: "http://public.example/plain" } }),
  );
  await expect(
    webFetch({ url: "https://public.example/secure" }, undefined, undefined, { fetcher: downgradeStub }),
  ).rejects.toThrow(/降级/);

  const crossOriginStub = vi.fn<typeof fetch>()
    .mockResolvedValueOnce(new Response(null, { status: 302, headers: { Location: "https://other.example/dest" } }))
    .mockResolvedValueOnce(new Response("ok", { status: 200, headers: { "Content-Type": "text/plain" } }));
  const redirected = await webFetch(
    {
      url: "https://origin-a.example/post",
      method: "POST",
      headers: {
        Authorization: "Bearer secret",
        Cookie: "sid=1",
        "X-Api-Key": "custom-secret",
        "Content-Type": "application/json",
        "Content-Encoding": "gzip",
        "Accept-Language": "zh-CN",
      },
      body: "{}",
    },
    undefined,
    undefined,
    { fetcher: crossOriginStub },
  );
  expect(redirected.ok).toBe(true);
  expect(crossOriginStub).toHaveBeenCalledTimes(2);
  const secondInit = crossOriginStub.mock.calls[1]![1]!;
  expect(secondInit.method).toBe("GET");
  expect(secondInit.body).toBeUndefined();
  const secondHeaders = Object.fromEntries(Object.entries((secondInit.headers ?? {}) as Record<string, string>).map(([k, v]) => [k.toLowerCase(), v]));
  expect(secondHeaders["authorization"]).toBeUndefined();
  expect(secondHeaders["cookie"]).toBeUndefined();
  expect(secondHeaders["x-api-key"]).toBeUndefined();
  expect(secondHeaders["content-type"]).toBeUndefined();
  expect(secondHeaders["content-encoding"]).toBeUndefined();
  expect(secondHeaders["accept-language"]).toBe("zh-CN");
  expect(secondHeaders["user-agent"]).toBe("NexBot/1.0");
});
