import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { CodexDesktopQueue, compareCodexVersion } from "./codex-desktop-queue.ts";
import { cliVersion, codexHasNoDaemonFlag, codexQueueHelp } from "./launch.ts";
const execFile = vi.hoisted(() => vi.fn());
vi.mock("node:child_process", async (importOriginal) => ({
    ...await importOriginal(),
    execFile,
}));
describe("compareCodexVersion", () => {
    it("orders stable releases above prereleases and compares numeric prerelease segments", () => {
        expect(compareCodexVersion("0.173.0", "0.173.0-alpha.4.1")).toBeGreaterThan(0);
        expect(compareCodexVersion("0.173.0-alpha.10", "0.173.0-alpha.4.1")).toBeGreaterThan(0);
        expect(compareCodexVersion("0.174.0-alpha.1", "0.173.0-alpha.4.1")).toBeGreaterThan(0);
        expect(compareCodexVersion("0.173.0-alpha.4.1", "0.173.0-alpha.4.1")).toBe(0);
        expect(compareCodexVersion("0.171.0-alpha.13", "0.173.0-alpha.4.1")).toBeLessThan(0);
        expect(compareCodexVersion("bad", "0.173.0")).toBeNull();
    });
});
describe("CodexDesktopQueue", () => {
    it("isolates synchronous Windows spawn failures and keeps a usable Desktop candidate", async () => {
        // Both files pass the real access() check. Only execution is simulated.
        const denied = process.execPath;
        const allowed = fileURLToPath(import.meta.url);
        execFile.mockImplementation((file, args, _options, done) => {
            if (file === denied)
                throw Object.assign(new Error("spawn EPERM"), { code: "EPERM" });
            if (args[0] === "--version")
                return done(null, "codex-cli 0.174.0");
            done(null, args.join(" ") === "queue --help" ? "Usage: codex queue --thread <THREAD> --message <TEXT>" : "");
        });
        const options = { platform: "win32" };
        await expect(cliVersion(denied, options)).resolves.toBeNull();
        await expect(codexQueueHelp(denied, options)).resolves.toBeNull();
        await expect(codexHasNoDaemonFlag(denied, options)).resolves.toBe(false);
        const blocked = new CodexDesktopQueue({ ...options, candidates: async () => [denied] });
        await blocked.refresh();
        expect(blocked.supports("0.174.0")).toBe(false);
        const queue = new CodexDesktopQueue({ ...options, candidates: async () => [denied, allowed] });
        await queue.refresh();
        expect(queue.supports("0.174.0")).toBe(true);
    });
    it("routes earlier threads through an upgraded queue-capable Desktop binary while rejecting older runtimes", async () => {
        const enqueue = vi.fn(async () => "Queued message q1 for thread 01a24216-b167-79f2-afe7-00cdda529039.");
        const queue = new CodexDesktopQueue({
            platform: "win32",
            candidates: async () => [
                "C:\\Codex\\old\\codex.exe",
                "C:\\Codex\\current\\codex.exe",
            ],
            probe: async (file) => file.includes("old")
                ? { version: "0.163.0", queueSupported: false }
                : { version: "0.174.0", queueSupported: true },
            enqueue,
        });
        await queue.refresh();
        expect(queue.supports("0.173.0-alpha.4.1")).toBe(true);
        expect(queue.supports("0.174.0")).toBe(true);
        expect(queue.supports("0.175.0-alpha.1")).toBe(false);
        await queue.send({
            home: "C:\\Users\\jiayu\\.codex",
            threadId: "01a24216-b167-79f2-afe7-00cdda529039",
            version: "0.173.0-alpha.4.1",
            text: "hello",
        });
        expect(enqueue).toHaveBeenCalledWith(expect.objectContaining({
            file: "C:\\Codex\\current\\codex.exe",
            threadId: "01a24216-b167-79f2-afe7-00cdda529039",
            text: "hello",
        }));
    });
    it("prefers an exact matching Desktop binary over a newer one when both exist", async () => {
        const enqueue = vi.fn(async () => "ok");
        const queue = new CodexDesktopQueue({
            platform: "darwin",
            candidates: async () => ["/Applications/Codex.app/Contents/Resources/codex", "/Applications/ChatGPT.app/Contents/Resources/codex"],
            probe: async (file) => file.includes("Codex.app")
                ? { version: "0.173.0-alpha.4.1", queueSupported: true }
                : { version: "0.174.0", queueSupported: true },
            enqueue,
        });
        await queue.refresh();
        await queue.send({
            home: "/Users/me/.codex",
            threadId: "01a24216-b167-79f2-afe7-00cdda529039",
            version: "0.173.0-alpha.4.1",
            text: "exact",
        });
        expect(enqueue).toHaveBeenCalledWith(expect.objectContaining({
            file: "/Applications/Codex.app/Contents/Resources/codex",
        }));
    });
});
