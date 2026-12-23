import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { FileReadError, readDeviceFile, resolveFilePath, secretReason } from "./file-read.ts";
describe("readDeviceFile", () => {
    const cleanups = [];
    afterEach(() => { for (const cleanup of cleanups.splice(0))
        cleanup(); });
    function folder() {
        const root = mkdtempSync(path.join(os.tmpdir(), "nex-file-read-"));
        cleanups.push(() => rmSync(root, { recursive: true, force: true }));
        const repo = path.join(root, "repo"), outside = path.join(root, "outside");
        mkdirSync(path.join(repo, "docs"), { recursive: true });
        mkdirSync(outside);
        writeFileSync(path.join(repo, "docs", "page.html"), "<h1>原型</h1>");
        writeFileSync(path.join(outside, "plan.md"), "# plan");
        return { root, repo, outside };
    }
    async function failure(work) {
        const error = await work.then(() => undefined, (cause) => cause);
        expect(error).toBeInstanceOf(FileReadError);
        return error;
    }
    it("reads relative to the session folder and absolute paths anywhere", async () => {
        const { repo, outside } = folder();
        const relative = await readDeviceFile("docs/page.html", { cwd: repo, maxBytes: 1000 });
        expect(Buffer.from(relative.data, "base64").toString()).toBe("<h1>原型</h1>");
        expect(relative.truncated).toBe(false);
        expect(path.isAbsolute(relative.path)).toBe(true);
        const absolute = await readDeviceFile(path.join(outside, "plan.md"), { cwd: repo, maxBytes: 1000 });
        expect(Buffer.from(absolute.data, "base64").toString()).toBe("# plan");
    });
    it("returns only the first bytes of a larger file", async () => {
        const { repo } = folder();
        const read = await readDeviceFile("docs/page.html", { cwd: repo, maxBytes: 4 });
        expect(Buffer.from(read.data, "base64").toString()).toBe("<h1>");
        expect(read.truncated).toBe(true);
        expect(read.size).toBe(Buffer.byteLength("<h1>原型</h1>"));
    });
    it("keeps a page preview inside its folder", async () => {
        const { repo, outside } = folder();
        expect((await failure(readDeviceFile(path.join(outside, "plan.md"), { cwd: repo, root: repo, maxBytes: 10 }))).code).toBe("not_found");
        expect((await failure(readDeviceFile("../outside/plan.md", { cwd: repo, root: repo, maxBytes: 10 }))).code).toBe("not_found");
    });
    it("refuses credentials and repository internals, also through a symlink", async () => {
        const { repo } = folder();
        writeFileSync(path.join(repo, ".env"), "TOKEN=x");
        writeFileSync(path.join(repo, ".env.example"), "TOKEN=");
        mkdirSync(path.join(repo, ".git"));
        writeFileSync(path.join(repo, ".git", "config"), "[remote]");
        expect((await failure(readDeviceFile(".env", { cwd: repo, maxBytes: 10 }))).code).toBe("invalid");
        expect((await failure(readDeviceFile(".git/config", { cwd: repo, maxBytes: 10 }))).code).toBe("invalid");
        expect((await readDeviceFile(".env.example", { cwd: repo, maxBytes: 10 })).size).toBe(6);
        let linked = false;
        try {
            symlinkSync(path.join(repo, ".env"), path.join(repo, "settings.txt"));
            linked = true;
        }
        catch { /* Windows without symlink rights */ }
        if (linked)
            expect((await failure(readDeviceFile("settings.txt", { cwd: repo, maxBytes: 10 }))).code).toBe("invalid");
    });
    it("reports missing files and folders", async () => {
        const { repo } = folder();
        expect((await failure(readDeviceFile("docs/none.html", { cwd: repo, maxBytes: 10 }))).code).toBe("not_found");
        expect((await failure(readDeviceFile("docs", { cwd: repo, maxBytes: 10 }))).message).toBe("这是一个文件夹");
    });
});
describe("resolveFilePath", () => {
    it("expands the home folder and refuses network and device paths", () => {
        expect(resolveFilePath("~/notes/a.md", "/repo", { homedir: "/home/u", platform: "linux" })).toBe(path.join("/home/u", "notes/a.md"));
        expect(() => resolveFilePath("\\\\server\\share\\a.txt", "/repo")).toThrow(FileReadError);
        expect(() => resolveFilePath("//server/share/a.txt", "/repo")).toThrow(FileReadError);
        expect(() => resolveFilePath("a.txt", "")).toThrow(FileReadError);
        if (process.platform === "win32") {
            expect(() => resolveFilePath("C:\\repo\\a.txt:secret", "C:\\repo", { platform: "win32" })).toThrow(FileReadError);
            expect(() => resolveFilePath("C:\\repo\\CON.txt", "C:\\repo", { platform: "win32" })).toThrow(FileReadError);
        }
    });
    it("names secrets by file and folder", () => {
        for (const secret of ["/u/.ssh/config", "/u/.claude/.credentials.json", "/u/.codex/auth.json", "/r/.env.local", "/r/certs/server.pem", "/u/id_ed25519", "/r/.git/HEAD"]) {
            expect(secretReason(secret), secret).toBeTruthy();
        }
        for (const plain of ["/r/.env.example", "/r/.github/workflows/ci.yml", "/r/.gitignore", "/u/id_ed25519.pub", "/r/src/env.ts"]) {
            expect(secretReason(plain), plain).toBeUndefined();
        }
    });
});
