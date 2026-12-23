import { EventEmitter } from "node:events";
import { existsSync, writeFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { killCliTree, spawnCli } from "../../procs.ts";
import { installHarness } from "./harness-install.ts";
vi.mock("../../procs.ts", () => ({ spawnCli: vi.fn(), killCliTree: vi.fn() }));
afterEach(() => vi.resetAllMocks());
function fakeChild() {
    return new EventEmitter();
}
function download(body) {
    vi.mocked(spawnCli).mockImplementationOnce((_file, args) => {
        const child = fakeChild();
        writeFileSync(args[args.indexOf("-o") + 1], body);
        queueMicrotask(() => child.emit("close", 0));
        return child;
    });
}
describe("device Harness installer", () => {
    it("runs only the fixed Codex installer, with proxy and without service credentials", async () => {
        const windows = process.platform === "win32";
        download(windows ? "param()\n" : "#!/bin/sh\n");
        vi.mocked(spawnCli).mockImplementationOnce(() => {
            const child = fakeChild();
            queueMicrotask(() => child.emit("close", 0));
            return child;
        });
        const env = { HTTPS_PROXY: "http://localhost:8080", NEXBOT_TOKEN: "fixture", CODEX_RELEASE: "custom" };
        await installHarness("codex", env, new AbortController().signal);
        const [[, args], [, command, opts]] = vi.mocked(spawnCli).mock.calls;
        expect(args.at(-1)).toBe(`https://chatgpt.com/codex/install.${windows ? "ps1" : "sh"}`);
        expect(command.at(-1)).toBe(args.at(-2));
        expect(opts.env).toEqual({ HTTPS_PROXY: env.HTTPS_PROXY, CODEX_NON_INTERACTIVE: "1" });
        expect(existsSync(command.at(-1))).toBe(false);
    });
    it("rejects a proxy error page and cleans up without running it", async () => {
        download("<html>Login required</html>");
        await expect(installHarness("claude", {}, new AbortController().signal)).rejects.toThrow("脚本格式异常");
        expect(spawnCli).toHaveBeenCalledTimes(1);
        expect(existsSync(vi.mocked(spawnCli).mock.calls[0][1].at(-2))).toBe(false);
    });
    it("stops the owned process tree if the device disconnects mid-download", async () => {
        const controller = new AbortController();
        const child = fakeChild();
        vi.mocked(killCliTree).mockResolvedValue(true);
        vi.mocked(spawnCli).mockImplementationOnce(() => {
            queueMicrotask(() => controller.abort());
            return child;
        });
        await expect(installHarness("agy", {}, controller.signal)).rejects.toMatchObject({ name: "AbortError" });
        expect(killCliTree).toHaveBeenCalledWith(child, 1000);
        expect(spawnCli).toHaveBeenCalledTimes(1);
    });
});
