import { describe, expect, it, vi } from "vitest";
import { tryManagedCodexQueue } from "./codex-native-queue.ts";
const threadId = "019a0000-0000-7000-8000-000000000009";
const target = { file: "C:\\Codex CLI\\codex.exe", version: "0.172.0", home: "C:\\profiles\\fixture", threadId, text: '--resume & "不是命令"\n第二行', cwd: "C:\\work", platform: "win32", env: { Codex_Home: "wrong" } };
const ack = `Queued message q1 for thread ${threadId}.`;
const help = "Usage: codex queue [OPTIONS] --thread <THREAD> --message <TEXT>";
function commands(queued, version = "codex-cli 0.172.0", usage = help) {
    return vi.fn(async (_file, args, _options) => ({ stdout: args[0] === "--version" ? version : args.includes("--help") ? usage : queued() }));
}
describe("Codex native queue for an owned terminal", () => {
    it("observes a rejected version probe even when spawning queue help throws synchronously", async () => {
        const guard = vi.fn(async () => 3000), onFallback = vi.fn();
        const run = vi.fn((_file, args) => {
            const denied = Object.assign(new Error("spawn EPERM"), { code: "EPERM" });
            if (args[0] === "--version")
                return Promise.reject(denied);
            throw denied;
        });
        expect(await tryManagedCodexQueue({ ...target, onFallback }, guard, run)).toBe(false);
        expect(onFallback).toHaveBeenCalledWith("probe");
        expect(guard).not.toHaveBeenCalled();
        expect(run).toHaveBeenCalledTimes(2);
    });
    it("enqueues once for the exact owner without opening a turn, invoking a shell or touching its composer", async () => {
        const run = commands(() => ack), guard = vi.fn(async () => 5500);
        expect(await tryManagedCodexQueue(target, guard, run)).toBe(true);
        expect(guard).toHaveBeenCalledTimes(1);
        expect(run).toHaveBeenCalledTimes(3);
        expect(run.mock.calls.at(-1)).toEqual([target.file, ["queue", "--thread", threadId, "--message=" + target.text], expect.objectContaining({ cwd: target.cwd, env: { CODEX_HOME: target.home }, shell: false, timeout: 5500 })]);
    });
    it.each([
        "Usage: codex.exe queue [OPTIONS]\r\n    --thread <THREAD>\r\n    --message <TEXT>",
        "Usage: codex queue [OPTIONS] --message <MESSAGE> --thread <THREAD_ID>",
    ])("recognizes both queue flags independently of help layout: %s", async (usage) => {
        const run = commands(() => ack, "codex-cli 0.177.3", usage);
        expect(await tryManagedCodexQueue({ ...target, version: "0.177.3" }, async () => 3000, run)).toBe(true);
        expect(run.mock.calls.filter(([, args]) => args.includes("--thread"))).toHaveLength(1);
    });
    it.each(["Usage: codex queue [OPTIONS] --thread <THREAD>", "Usage: codex queue-list --thread <THREAD> --message <TEXT>", "Usage: codex queue --thread <THREAD> --message-file <TEXT>"])("does not infer queue support from %s", async (usage) => {
        const run = commands(() => ack, undefined, usage), onFallback = vi.fn();
        expect(await tryManagedCodexQueue({ ...target, onFallback }, async () => 3000, run)).toBe(false);
        expect(onFallback).toHaveBeenCalledWith("unsupported");
        expect(run).toHaveBeenCalledTimes(2);
    });
    it.each(["old consumer", "prerelease 0.172", "different version", "no queue", "cmd shim", "not a native id"])('does not write with %s', async (condition) => {
        const input = { ...target, ...(condition === "old consumer" && { version: "0.162.1" }), ...(condition === "prerelease 0.172" && { version: "0.172.0-alpha.1" }), ...(condition === "cmd shim" && { file: "C:\\bin\\codex.cmd" }), ...(condition === "not a native id" && { threadId: "a session name" }) };
        // Probe the actual old consumer. A stale session version with a new executable is supported below.
        const installed = condition === "different version" ? "0.162.1" : input.version;
        const run = commands(() => { throw Error("unexpected write"); }, "codex-cli " + installed, condition === "no queue" ? "Unknown subcommand" : undefined);
        const guard = vi.fn(async () => 1000);
        expect(await tryManagedCodexQueue(input, guard, run)).toBe(false);
        expect(guard).not.toHaveBeenCalled();
    });
    it("supports prerelease versions strictly newer than 0.172 when --version and queue --help match", async () => {
        const run = commands(() => ack, "codex-cli 0.179.0-alpha.5.1");
        expect(await tryManagedCodexQueue({ ...target, version: "0.179.0-alpha.5.1" }, async () => 3000, run)).toBe(true);
        expect(run.mock.calls.filter(([, args]) => args.includes("--thread"))).toHaveLength(1);
    });
    it("trusts the installed queue-capable Codex when the session recorded an older version", async () => {
        const run = commands(() => ack, "codex-cli 0.177.3");
        expect(await tryManagedCodexQueue({ ...target, version: "0.162.1" }, async () => 3000, run)).toBe(true);
    });
    it.each(["lost reply", "wrong thread", "missing receipt"])('never retries or falls through after a possible write: %s', async (failure) => {
        const run = commands(() => { if (failure === "lost reply")
            throw Error("timeout"); return failure === "wrong thread" ? ack.replace(threadId, "019a0000-0000-7000-8000-000000000010") : ""; });
        await expect(tryManagedCodexQueue(target, async () => 1000, run)).rejects.toMatchObject({ code: "unknown" });
        expect(run.mock.calls.filter(([, args]) => args.includes("--thread"))).toHaveLength(1);
    });
    it("does not enqueue after losing the originating session during a capability probe", async () => {
        const run = commands(() => ack);
        await expect(tryManagedCodexQueue(target, async () => { throw Error("disconnected"); }, run)).rejects.toThrow("disconnected");
        expect(run.mock.calls.some(([, args]) => args.includes("--thread"))).toBe(false);
    });
});
