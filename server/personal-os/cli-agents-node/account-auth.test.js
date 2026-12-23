import { chmodSync, existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { CliAccountAuth } from "./account-auth.ts";
import { CliAccountManager, HOST_AUTH_STRIP_ENV_VARS, stripEnvVars } from "./accounts.ts";
import { AGY_LEGACY_TOKEN_FILE } from "./agy-profile.ts";
import { CliLocalStore } from "./local-store.ts";
let root;
let store;
beforeEach(() => {
    root = mkdtempSync(path.join(os.tmpdir(), "cli-auth-test-"));
    store = new CliLocalStore(path.join(root, "local.db"));
});
afterEach(() => {
    store.close();
    rmSync(root, { recursive: true, force: true });
});
describe("CliAccountAuth concurrency and generation guards", () => {
    it("blocks duplicate concurrent API key submits synchronously before awaiting", async () => {
        const dir = path.join(root, "codex-work");
        mkdirSync(dir, { recursive: true });
        let releaseFindCli = null;
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            findCli: async () => null,
        });
        const acc = await manager.upsert({ engine: "codex", name: "Work", configDir: dir, sharedHome: false });
        let callCount = 0;
        const auth = new CliAccountAuth({
            accounts: manager,
            findCli: async () => {
                callCount += 1;
                if (callCount === 2) {
                    await new Promise((resolve) => { releaseFindCli = resolve; });
                }
                return "codex-fake";
            },
            onUpdate: () => undefined,
            systemProxy: async () => ({}),
        });
        const started = await auth.start({ flowId: "flow-1", accountId: acc.id, method: "apikey" });
        expect(started.phase).toBe("code_input");
        const first = auth.submit({ flowId: "flow-1", value: "sk-test-1" });
        // Second submit while first is still awaiting must reject immediately because phase flipped to `submitting`.
        await expect(auth.submit({ flowId: "flow-1", value: "sk-test-2" })).rejects.toThrow(/当前阶段无法提交/);
        await auth.cancel("flow-1", "cancelled");
        releaseFindCli?.();
        await first;
        await auth.dispose();
    });
    it("suppresses stale cancellation events when the same flowId is restarted", async () => {
        const dir = path.join(root, "codex-work-2");
        mkdirSync(dir, { recursive: true });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            findCli: async () => null,
        });
        const acc = await manager.upsert({ engine: "codex", name: "Work2", configDir: dir, sharedHome: false });
        const events = [];
        const auth = new CliAccountAuth({
            accounts: manager,
            findCli: async () => "codex-fake",
            onUpdate: (ev) => events.push(ev),
            systemProxy: async () => ({}),
        });
        await auth.start({ flowId: "same-id", accountId: acc.id, method: "apikey" });
        events.length = 0;
        const restarted = await auth.start({ flowId: "same-id", accountId: acc.id, method: "apikey" });
        expect(restarted.phase).toBe("code_input");
        expect(events.some((e) => e.phase === "cancelled")).toBe(false);
        await auth.dispose();
    });
    it("rejects a superseded submit RPC instead of returning a stale view for a restarted flowId", async () => {
        const dir = path.join(root, "codex-work-3");
        mkdirSync(dir, { recursive: true });
        let releaseFindCli = null;
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            findCli: async () => null,
        });
        const acc = await manager.upsert({ engine: "codex", name: "Work3", configDir: dir, sharedHome: false });
        let callCount = 0;
        const auth = new CliAccountAuth({
            accounts: manager,
            findCli: async () => {
                callCount += 1;
                if (callCount === 2) {
                    await new Promise((resolve) => { releaseFindCli = resolve; });
                }
                return "codex-fake";
            },
            onUpdate: () => undefined,
            systemProxy: async () => ({}),
        });
        await auth.start({ flowId: "reuse-id", accountId: acc.id, method: "apikey" });
        const pendingSubmit = auth.submit({ flowId: "reuse-id", value: "sk-old" });
        // Restart the same flowId while the old submit is still in flight.
        const nextFlow = await auth.start({ flowId: "reuse-id", accountId: acc.id, method: "apikey" });
        expect(nextFlow.phase).toBe("code_input");
        releaseFindCli?.();
        await expect(pendingSubmit).rejects.toThrow(/替换/);
        await auth.dispose();
    });
    it("rejects a superseded submit when replaced during prepareForUse", async () => {
        const dir = path.join(root, "codex-work-4");
        mkdirSync(dir, { recursive: true });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            findCli: async () => null,
        });
        const acc = await manager.upsert({ engine: "codex", name: "Work4", configDir: dir, sharedHome: false });
        let releasePrepare = null;
        let prepCalls = 0;
        const origPrepare = manager.prepareForUse.bind(manager);
        manager.prepareForUse = async (resolved) => {
            prepCalls += 1;
            if (prepCalls === 2) {
                await new Promise((resolve) => { releasePrepare = resolve; });
            }
            return origPrepare(resolved);
        };
        const auth = new CliAccountAuth({
            accounts: manager,
            findCli: async () => "codex-fake",
            onUpdate: () => undefined,
            systemProxy: async () => ({}),
        });
        await auth.start({ flowId: "prep-id", accountId: acc.id, method: "apikey" });
        const pendingSubmit = auth.submit({ flowId: "prep-id", value: "sk-old" });
        await Promise.resolve();
        const restarted = await auth.start({ flowId: "prep-id", accountId: acc.id, method: "apikey" });
        expect(restarted.phase).toBe("code_input");
        releasePrepare?.();
        await expect(pendingSubmit).rejects.toThrow(/替换/);
        await auth.dispose();
    });
});
function makeAgyTestEnv(extra = {}) {
    const env = { ...process.env };
    stripEnvVars(env, [
        ...HOST_AUTH_STRIP_ENV_VARS,
        "HOME",
        "USERPROFILE",
        "FAKE_AGY_REPORT",
        "FAKE_AGY_WRITE_TOKEN",
        "FAKE_AGY_TOKEN_PAYLOAD",
        "FAKE_AGY_INTERACTIVE",
        "FAKE_AGY_STDIN_LOG",
    ], process.platform);
    env.HOME = root;
    env.USERPROFILE = root;
    env.AGY_UNIFIED_LOGIN = "0";
    return { ...env, ...extra };
}
function writeFakeAgy(binDir) {
    mkdirSync(binDir, { recursive: true });
    const script = path.join(binDir, "fake-agy.mjs");
    writeFileSync(script, [
        "#!/usr/bin/env node",
        'import { writeFileSync } from "node:fs";',
        'import path from "node:path";',
        "const report = process.env.FAKE_AGY_REPORT;",
        "if (report) {",
        "  writeFileSync(report, JSON.stringify({",
        "    cwd: process.cwd(),",
        "    argv: process.argv.slice(2),",
        "    forceFile: process.env.AGY_CLI_FORCE_FILE_TOKEN_STORAGE,",
        "    display: process.env.DISPLAY,",
        "    wayland: process.env.WAYLAND_DISPLAY,",
        "  }));",
        "}",
        'if (process.env.FAKE_AGY_INTERACTIVE === "1") {',
        '  process.stdout.write("Open https://accounts.google.com/o/oauth2/v2/auth?state=test \\n");',
        '  process.stdin.setEncoding("utf8");',
        '  process.stdin.on("data", (chunk) => {',
        "    if (process.env.FAKE_AGY_STDIN_LOG) writeFileSync(process.env.FAKE_AGY_STDIN_LOG, chunk);",
        "    process.exit(0);",
        "  });",
        "  setTimeout(() => process.exit(1), 5000);",
        "} else {",
        '  if (process.env.FAKE_AGY_TOKEN_PAYLOAD !== undefined && process.env.ANTIGRAVITY_CLI_CONFIG_DIR) {',
        `    writeFileSync(path.join(process.env.ANTIGRAVITY_CLI_CONFIG_DIR, ${JSON.stringify(AGY_LEGACY_TOKEN_FILE)}), process.env.FAKE_AGY_TOKEN_PAYLOAD);`,
        '  } else if (process.env.FAKE_AGY_WRITE_TOKEN === "1" && process.env.ANTIGRAVITY_CLI_CONFIG_DIR) {',
        `    writeFileSync(path.join(process.env.ANTIGRAVITY_CLI_CONFIG_DIR, ${JSON.stringify(AGY_LEGACY_TOKEN_FILE)}), JSON.stringify({ access_token: "ok" }));`,
        "  }",
        "  process.exit(0);",
        "}",
        "",
    ].join("\n"));
    if (process.platform !== "win32")
        chmodSync(script, 0o755);
    if (process.platform === "win32") {
        const cmd = path.join(binDir, "fake-agy.cmd");
        writeFileSync(cmd, '@node "%~dp0fake-agy.mjs" %*\r\n');
        return cmd;
    }
    return script;
}
describe("CliAccountAuth Antigravity login verification", () => {
    it("fails when non-built-in agy acp --login exits 0 without writing a token file", async () => {
        const dir = path.join(root, "agy-no-token");
        const reportFile = path.join(root, "report-no-token.json");
        mkdirSync(dir, { recursive: true });
        const fakeAgy = writeFakeAgy(path.join(root, "bin-1"));
        const baseEnv = makeAgyTestEnv({ FAKE_AGY_REPORT: reportFile });
        if (process.platform !== "win32") {
            baseEnv.DISPLAY = ":0";
            baseEnv.WAYLAND_DISPLAY = "wayland-0";
        }
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: baseEnv,
            findCli: async () => null,
            systemProxy: async () => ({}),
        });
        const acc = await manager.upsert({ engine: "agy", name: "NoToken", configDir: dir });
        let resolveTerminal;
        const terminalPromise = new Promise((resolve) => { resolveTerminal = resolve; });
        const auth = new CliAccountAuth({
            accounts: manager,
            findCli: async () => fakeAgy,
            env: baseEnv,
            systemProxy: async () => ({}),
            onUpdate: (ev) => {
                if (ev.phase === "failed" || ev.phase === "succeeded" || ev.phase === "cancelled") {
                    resolveTerminal(ev);
                }
            },
        });
        await auth.start({ flowId: "agy-fail", accountId: acc.id, method: "oauth" });
        const terminal = await terminalPromise;
        expect(terminal.phase).toBe("failed");
        expect(terminal.errorCode).toBe("failed");
        expect(terminal.error).toContain("未在隔离目录检测到凭据文件");
        expect(manager.listViews().find((v) => v.id === acc.id)?.status).toBe("unauth");
        const report = JSON.parse(readFileSync(reportFile, "utf8"));
        expect(report.argv.slice(0, 2)).toEqual(["acp", "--login"]);
        expect(report.forceFile).toBe("1");
        expect(path.basename(report.cwd)).toMatch(/^nexbot-agy-login-/);
        if (process.platform !== "win32") {
            expect(report.display).toBeUndefined();
            expect(report.wayland).toBeUndefined();
            expect(existsSync(report.cwd)).toBe(false);
        }
        await auth.dispose();
    });
    it("succeeds when non-built-in agy acp --login writes a token file in the isolated dir", async () => {
        const dir = path.join(root, "agy-with-token");
        mkdirSync(dir, { recursive: true });
        const fakeAgy = writeFakeAgy(path.join(root, "bin-2"));
        const baseEnv = makeAgyTestEnv({ FAKE_AGY_WRITE_TOKEN: "1" });
        let changesAfterUpsert = 0;
        let resolveProbed = null;
        const probedPromise = new Promise((resolve) => { resolveProbed = resolve; });
        let armed = false;
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: baseEnv,
            findCli: async () => null,
            systemProxy: async () => ({}),
            onChanged: () => {
                if (!armed)
                    return;
                changesAfterUpsert += 1;
                if (changesAfterUpsert >= 2)
                    resolveProbed?.();
            },
        });
        const acc = await manager.upsert({ engine: "agy", name: "WithToken", configDir: dir });
        armed = true;
        let resolveTerminal;
        const terminalPromise = new Promise((resolve) => { resolveTerminal = resolve; });
        const auth = new CliAccountAuth({
            accounts: manager,
            findCli: async () => fakeAgy,
            env: baseEnv,
            systemProxy: async () => ({}),
            onUpdate: (ev) => {
                if (ev.phase === "failed" || ev.phase === "succeeded" || ev.phase === "cancelled") {
                    resolveTerminal(ev);
                }
            },
        });
        await auth.start({ flowId: "agy-ok", accountId: acc.id, method: "oauth" });
        const terminal = await terminalPromise;
        expect(terminal.phase).toBe("succeeded");
        expect(manager.listViews().find((v) => v.id === acc.id)?.status).toBe("ok");
        // Wait for markStatus + background probeAll started in `succeed()` before `afterEach` closes SQLite.
        await probedPromise;
        await auth.dispose();
    });
    it("fails on re-login when existing token is unchanged or replaced with {}, and succeeds on new token", async () => {
        const dir = path.join(root, "agy-relogin");
        mkdirSync(dir, { recursive: true });
        const fakeAgy = writeFakeAgy(path.join(root, "bin-3"));
        const managerEnv = makeAgyTestEnv();
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: managerEnv,
            findCli: async () => null,
            systemProxy: async () => ({}),
        });
        const acc = await manager.upsert({ engine: "agy", name: "Relogin", configDir: dir });
        const resolved = manager.resolveById(acc.id, "agy");
        const tokenPath = path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE);
        const runLogin = async (flowId, payload) => {
            const env = { ...managerEnv };
            if (payload !== undefined)
                env.FAKE_AGY_TOKEN_PAYLOAD = payload;
            let resolveTerminal;
            const done = new Promise((resolve) => { resolveTerminal = resolve; });
            const auth = new CliAccountAuth({
                accounts: manager,
                findCli: async () => fakeAgy,
                env,
                systemProxy: async () => ({}),
                onUpdate: (ev) => {
                    if (ev.phase === "failed" || ev.phase === "succeeded" || ev.phase === "cancelled")
                        resolveTerminal(ev);
                },
            });
            await auth.start({ flowId, accountId: acc.id, method: "oauth" });
            const terminal = await done;
            await auth.dispose();
            return terminal;
        };
        writeFileSync(tokenPath, JSON.stringify({ access_token: "old" }));
        const unchanged = await runLogin("relogin-unchanged");
        expect(unchanged.phase).toBe("failed");
        expect(unchanged.error).toContain("凭据未更新");
        const emptyObj = await runLogin("relogin-empty", "{}");
        expect(emptyObj.phase).toBe("failed");
        expect(emptyObj.error).toContain("未在隔离目录检测到凭据文件");
        writeFileSync(tokenPath, JSON.stringify({ access_token: "old-2" }));
        const updated = await runLogin("relogin-new", JSON.stringify({ access_token: "fresh" }));
        expect(updated.phase).toBe("succeeded");
        expect(manager.listViews().find((v) => v.id === acc.id)?.status).toBe("ok");
        manager.dispose();
    });
    it("rejects reusing an active flowId across different accounts", async () => {
        const dirA = path.join(root, "codex-a");
        const dirB = path.join(root, "codex-b");
        mkdirSync(dirA, { recursive: true });
        mkdirSync(dirB, { recursive: true });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli: async () => null,
            systemProxy: async () => ({}),
        });
        const accA = await manager.upsert({ engine: "codex", name: "A", configDir: dirA, sharedHome: false });
        const accB = await manager.upsert({ engine: "codex", name: "B", configDir: dirB, sharedHome: false });
        const auth = new CliAccountAuth({
            accounts: manager,
            findCli: async () => "codex-fake",
            systemProxy: async () => ({}),
            onUpdate: () => undefined,
        });
        await auth.start({ flowId: "shared-flow", accountId: accA.id, method: "apikey" });
        await expect(auth.start({ flowId: "shared-flow", accountId: accB.id, method: "apikey" })).rejects.toThrow(/其他账号占用/);
        await auth.dispose();
        manager.dispose();
    });
    it("refuses to write auth code to stdin when the agy directory changes before submit", async () => {
        const dir = path.join(root, "agy-swap");
        const stdinLog = path.join(root, "stdin-log.txt");
        mkdirSync(dir, { recursive: true });
        const fakeAgy = writeFakeAgy(path.join(root, "bin-4"));
        const baseEnv = makeAgyTestEnv({ FAKE_AGY_INTERACTIVE: "1", FAKE_AGY_STDIN_LOG: stdinLog });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: baseEnv,
            findCli: async () => null,
            systemProxy: async () => ({}),
        });
        const acc = await manager.upsert({ engine: "agy", name: "Swap", configDir: dir });
        let resolveReady;
        const ready = new Promise((resolve) => { resolveReady = resolve; });
        const auth = new CliAccountAuth({
            accounts: manager,
            findCli: async () => fakeAgy,
            env: baseEnv,
            systemProxy: async () => ({}),
            onUpdate: (ev) => {
                if (ev.phase === "code_input")
                    resolveReady();
            },
        });
        await auth.start({ flowId: "agy-swap-flow", accountId: acc.id, method: "oauth" });
        await ready;
        // Remove the directory before submitting the auth code so identity verification fails.
        rmSync(dir, { recursive: true, force: true });
        const submitted = await auth.submit({ flowId: "agy-swap-flow", value: "secret-code-123" });
        expect(submitted.phase).toBe("failed");
        expect(submitted.error).toContain("目录发生变更");
        expect(existsSync(stdinLog)).toBe(false);
        await auth.dispose();
        manager.dispose();
    });
});
