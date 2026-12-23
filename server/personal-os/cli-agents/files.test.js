import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { CoreStore } from "../store.ts";
import { CliFiles, SITE_CSP, SITE_PREFIX } from "./files.ts";
import { CliOpError } from "./hub.ts";
const KEY = "d1:claude:s1";
describe("CliFiles", () => {
    const cleanups = [];
    afterEach(() => { for (const cleanup of cleanups.splice(0))
        cleanup(); });
    function setup(files, cwd = "D:\\repo") {
        const dir = mkdtempSync(path.join(os.tmpdir(), "cli-files-"));
        const store = new CoreStore(dir, randomBytes(32), "synthetic");
        cleanups.push(() => { store.close(); rmSync(dir, { recursive: true, force: true }); });
        const calls = [];
        const hub = {
            session: (key) => key === KEY ? { cwd } : null,
            async file(_actor, _key, target, options) {
                calls.push({ path: target, ...options });
                const absolute = /^[A-Za-z]:/.test(target) ? target : `${cwd}\\${target.replace(/\//g, "\\")}`;
                const content = files[absolute.toLowerCase()];
                if (content === undefined)
                    throw new CliOpError("not_found", "文件不存在");
                if (options.root && !absolute.toLowerCase().startsWith(options.root.toLowerCase() + "\\"))
                    throw new CliOpError("not_found", "文件不存在");
                const bytes = Buffer.from(content);
                return { path: absolute, size: bytes.length, mtime: 1, data: bytes.subarray(0, options.maxBytes).toString("base64"), truncated: bytes.length > options.maxBytes };
            },
        };
        let now = 1_000_000;
        const service = new CliFiles(hub, store, () => now);
        return { service, calls, advance: (ms) => { now += ms; } };
    }
    it("returns text with its format and colours", async () => {
        const { service } = setup({ "d:\\repo\\src\\a.ts": "const a = 1;" });
        const view = await service.view("login", KEY, "src/a.ts");
        expect(view).toMatchObject({ path: "D:\\repo\\src\\a.ts", name: "a.ts", kind: "text", content: "const a = 1;", format: "TypeScript", truncated: false });
        expect(view.highlights?.length).toBeGreaterThan(0);
    });
    it("asks only for metadata of media and reports binary text", async () => {
        const { service, calls } = setup({ "d:\\repo\\a.png": "PNG", "d:\\repo\\b.txt": "a\u0000b" });
        expect(await service.view("login", KEY, "a.png")).toMatchObject({ kind: "image", size: 3 });
        expect(calls[0].maxBytes).toBe(1);
        expect(await service.view("login", KEY, "b.txt")).toMatchObject({ kind: "binary" });
    });
    it("serves a page and its assets under the session folder with the token alone", async () => {
        const { service } = setup({ "d:\\repo\\docs\\page.html": "<link href='../assets/x.css'>", "d:\\repo\\assets\\x.css": "body{}" });
        const { url } = await service.site("login", KEY, "docs/page.html");
        expect(url).toMatch(new RegExp(`^${SITE_PREFIX}[\\w-]{43}/docs/page\\.html$`));
        const page = await service.serveSite(url);
        expect(page.status).toBe(200);
        expect(page.headers["Content-Type"]).toBe("text/html; charset=utf-8");
        expect(page.headers["Content-Security-Policy"]).toBe(SITE_CSP);
        expect(SITE_CSP).toMatch(/^sandbox allow-scripts/);
        expect(SITE_CSP).not.toContain("allow-same-origin");
        const css = await service.serveSite(url.replace("docs/page.html", "assets/x.css"));
        expect([css.status, String(css.body)]).toEqual([200, "body{}"]);
    });
    it("refuses escapes, unknown tokens, stale tokens and closed logins", async () => {
        const { service, advance } = setup({ "d:\\repo\\page.html": "<p>x</p>", "d:\\secret.txt": "s" });
        const { url } = await service.site("login", KEY, "page.html");
        const token = url.slice(SITE_PREFIX.length).split("/")[0];
        expect((await service.serveSite(`${SITE_PREFIX}${token}/..%2Fsecret.txt`)).status).toBe(404);
        expect((await service.serveSite(`${SITE_PREFIX}${token}/%2e%2e/secret.txt`)).status).toBe(404);
        expect((await service.serveSite(`${SITE_PREFIX}${"x".repeat(43)}/page.html`)).status).toBe(404);
        advance(21 * 60_000);
        expect((await service.serveSite(url)).status).toBe(404);
        const again = await service.site("login", KEY, "page.html");
        service.closeSession("login");
        expect((await service.serveSite(again.url)).status).toBe(404);
    });
    it("previews only HTML", async () => {
        const { service } = setup({ "d:\\repo\\a.ts": "x" });
        await expect(service.site("login", KEY, "a.ts")).rejects.toMatchObject({ code: "invalid" });
    });
    it("downloads raw bytes that never run as a page", async () => {
        const { service } = setup({ "d:\\repo\\icon.svg": "<svg onload='x()'/>" });
        expect(await service.view("login", KEY, "icon.svg")).toMatchObject({ kind: "image", content: "<svg onload='x()'/>", format: "SVG" });
        const raw = await service.raw("login", KEY, "icon.svg", false);
        expect(raw.status).toBe(200);
        expect(raw.headers["Content-Security-Policy"]).toMatch(/^sandbox;/);
        expect((await service.raw("login", KEY, "missing.svg", false)).status).toBe(404);
    });
});
