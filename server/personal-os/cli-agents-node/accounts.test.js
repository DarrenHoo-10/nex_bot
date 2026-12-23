import { linkSync, mkdtempSync, mkdirSync, renameSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createAccountQuotaProbe } from "./account-quota.ts";
import { CLAUDE_STRIP_ENV_VARS, CliAccountManager, HOST_AUTH_STRIP_ENV_VARS, assignEnvVars, stripEnvVars, } from "./accounts.ts";
import { AGY_LEGACY_TOKEN_FILE, probeAgyUsage, readAgyTokenFile, } from "./agy-profile.ts";
import { prepareAgyResume, resolveAgyResumeAccount } from "./bridge.ts";
import { createDefaultHarnessDrivers } from "./harness-drivers.ts";
import { CliLocalStore } from "./local-store.ts";
let root;
let store;
beforeEach(() => {
    root = mkdtempSync(path.join(os.tmpdir(), "cli-accounts-test-"));
    store = new CliLocalStore(path.join(root, "local.db"));
});
afterEach(() => {
    store.close();
    rmSync(root, { recursive: true, force: true });
});
describe("cli account env isolation and config serialization", () => {
    it("strips CLAUDE_CODE_OAUTH_TOKEN and other host auth vars case-insensitively on Windows", () => {
        expect(HOST_AUTH_STRIP_ENV_VARS).toContain("CLAUDE_CODE_OAUTH_TOKEN");
        expect(CLAUDE_STRIP_ENV_VARS).toContain("CLAUDECODE");
        const env = {
            Claude_Code_OAuth_Token: "secret",
            anthropic_api_key: "sk-ant",
            CLAUDECODE: "1",
            KEEP_ME: "ok",
        };
        stripEnvVars(env, [...CLAUDE_STRIP_ENV_VARS, ...HOST_AUTH_STRIP_ENV_VARS], "win32");
        expect(env).toEqual({ KEEP_ME: "ok" });
        assignEnvVars(env, { CLAUDE_CONFIG_DIR: "C:\\a" }, "win32");
        env.claude_config_dir = "C:\\stale";
        assignEnvVars(env, { CLAUDE_CONFIG_DIR: "C:\\b" }, "win32");
        expect(env.CLAUDE_CONFIG_DIR).toBe("C:\\b");
        expect(env.claude_config_dir).toBeUndefined();
    });
    it("serializes concurrent upserts targeting the same directory", async () => {
        const dir = path.join(root, "claude-work");
        mkdirSync(dir, { recursive: true });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            findCli: async () => null,
        });
        const results = await Promise.allSettled([
            manager.upsert({ engine: "claude", name: "Work A", configDir: dir }),
            manager.upsert({ engine: "claude", name: "Work B", configDir: dir }),
        ]);
        const fulfilled = results.filter((r) => r.status === "fulfilled");
        const rejected = results.filter((r) => r.status === "rejected");
        expect(fulfilled).toHaveLength(1);
        expect(rejected).toHaveLength(1);
    });
    it("re-checks canonical directory and rejects symlinked credential files in prepareForUse", async () => {
        const dirA = path.join(root, "claude-a");
        const dirB = path.join(root, "claude-b");
        mkdirSync(dirA, { recursive: true });
        mkdirSync(dirB, { recursive: true });
        writeFileSync(path.join(dirA, ".credentials.json"), "{}");
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            findCli: async () => null,
        });
        const accA = await manager.upsert({ engine: "claude", name: "A", configDir: dirA });
        const accB = await manager.upsert({ engine: "claude", name: "B", configDir: dirB });
        expect(accA.id).not.toBe(accB.id);
        let linked = false;
        try {
            symlinkSync(path.join(dirA, ".credentials.json"), path.join(dirB, ".credentials.json"));
            linked = true;
        }
        catch {
            // Unprivileged Windows environments without Developer Mode cannot create file symlinks.
        }
        if (linked) {
            const resolvedB = manager.resolveById(accB.id, "claude");
            await expect(manager.prepareForUse(resolvedB)).rejects.toThrow(/符号链接/);
        }
    });
    it("serves session account bindings from the in-memory map", () => {
        store.setSessionAccount("claude:s1", "acc_1");
        expect(store.getSessionAccount("claude:s1")).toBe("acc_1");
        expect(store.getSessionAccount("claude:missing")).toBeNull();
    });
    it("does not overwrite newer status with stale in-flight probe results", async () => {
        const dir = path.join(root, "claude-p");
        mkdirSync(dir, { recursive: true });
        let releaseSlow = null;
        let slowStarted = null;
        const waitSlowStarted = new Promise((resolve) => { slowStarted = resolve; });
        let calls = 0;
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            findCli: async () => {
                calls += 1;
                if (calls === 2) {
                    slowStarted?.();
                    await new Promise((resolve) => { releaseSlow = resolve; });
                }
                return null;
            },
        });
        const acc = await manager.upsert({ engine: "claude", name: "P", configDir: dir });
        const resolved = manager.resolveById(acc.id, "claude");
        // Start a slow probe while account has no credentials (would resolve to "unauth").
        const slowProbe = manager.probeOne(resolved, false, true);
        await waitSlowStarted;
        // Meanwhile mark the account logged in ("ok"), bumping its per-account version.
        manager.markStatus(acc.id, "ok");
        expect(manager.listViews().find((v) => v.id === acc.id)?.status).toBe("ok");
        // Release the stale probe and verify it cannot overwrite "ok" with "unauth".
        releaseSlow?.();
        await slowProbe;
        expect(calls).toBe(2);
        expect(manager.listViews().find((v) => v.id === acc.id)?.status).toBe("ok");
    });
    it("reports ambiguous in matchByConfigDirStrict when a custom shared-home Codex account shares the default dir", async () => {
        const defaultCodex = path.join(root, ".codex");
        const shadowDir = path.join(root, "codex-work");
        mkdirSync(defaultCodex, { recursive: true });
        mkdirSync(shadowDir, { recursive: true });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli: async () => null,
        });
        expect(manager.matchByConfigDirStrict("codex", defaultCodex).kind).toBe("unique");
        await manager.upsert({ engine: "codex", name: "Work", configDir: shadowDir, sharedHome: true });
        const strict = manager.matchByConfigDirStrict("codex", defaultCodex);
        expect(strict.kind).toBe("ambiguous");
        if (strict.kind === "ambiguous")
            expect(strict.accounts).toHaveLength(2);
    });
});
describe("Antigravity CLI account isolation and probing", () => {
    it("injects file token storage flags only for non-built-in agy accounts and strips host AGY overrides", async () => {
        const dir = path.join(root, "agy-work");
        mkdirSync(dir, { recursive: true });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli: async () => null,
            systemProxy: async () => ({}),
        });
        const acc = await manager.upsert({ engine: "agy", name: "Work", configDir: dir });
        const custom = manager.resolveById(acc.id, "agy");
        const builtIn = manager.resolveById("default:agy", "agy");
        const baseEnv = {
            HOME: root,
            ANTIGRAVITY_GEMINI_DIR: "/host/g",
            ANTIGRAVITY_APP_DATA_DIR: "/host/app",
            ANTIGRAVITY_CREDENTIAL_SCOPE: "host",
            AGY_ACP_CCPA_PROJECT: "proj",
            AGY_ACP_ENABLE_OAUTH: "1",
        };
        const customEnv = manager.buildIsolatedEnv(custom, baseEnv);
        expect(customEnv.AGY_CLI_FORCE_FILE_TOKEN_STORAGE).toBe("1");
        expect(customEnv.AGY_ACP_FORCE_FILE_STORAGE).toBe("1");
        expect(customEnv.SSH_CONNECTION).toBe("127.0.0.1 0 127.0.0.1 0");
        expect(customEnv.ANTIGRAVITY_GEMINI_DIR).toBeUndefined();
        expect(customEnv.ANTIGRAVITY_APP_DATA_DIR).toBeUndefined();
        expect(customEnv.ANTIGRAVITY_CREDENTIAL_SCOPE).toBeUndefined();
        expect(customEnv.AGY_ACP_CCPA_PROJECT).toBeUndefined();
        expect(customEnv.AGY_ACP_ENABLE_OAUTH).toBeUndefined();
        const builtInEnv = manager.buildIsolatedEnv(builtIn, { HOME: root });
        expect(builtInEnv.AGY_CLI_FORCE_FILE_TOKEN_STORAGE).toBeUndefined();
        expect(builtInEnv.AGY_ACP_FORCE_FILE_STORAGE).toBeUndefined();
    });
    it("short-circuits missing-token non-built-in agy to unauth without spawning, and keeps cached weekly on failure", async () => {
        const dir = path.join(root, "agy-probe");
        mkdirSync(dir, { recursive: true });
        const probeAgy = vi.fn(async (_opts) => ({ kind: "failed" }));
        const probeQuota = vi.fn(async () => undefined);
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli: async () => "/fake/agy",
            systemProxy: async () => ({}),
            probeAgyUsage: probeAgy,
            probeQuota,
        });
        const acc = await manager.upsert({ engine: "agy", name: "Probe", configDir: dir });
        const resolved = manager.resolveById(acc.id, "agy");
        const missing = await manager.probeOne(resolved, true, true);
        expect(missing.status).toBe("unauth");
        expect(probeAgy).not.toHaveBeenCalled();
        expect(probeQuota).not.toHaveBeenCalled();
        writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "tok" }));
        const weekly = [{ provider: "Gemini", usedPercent: 39.21, observedAt: 1_700_000_000_000 }];
        probeAgy.mockResolvedValueOnce({ kind: "ok", weekly });
        const okView = await manager.probeOne(resolved, true, true);
        expect(okView.status).toBe("ok");
        expect(okView.weekly).toEqual(weekly);
        expect(probeAgy).toHaveBeenCalledTimes(1);
        expect(probeQuota).not.toHaveBeenCalled();
        probeAgy.mockResolvedValueOnce({ kind: "failed" });
        const failedView = await manager.probeOne(resolved, true, true);
        expect(failedView.status).toBe("ok");
        expect(failedView.weekly).toEqual(weekly);
        expect(probeAgy).toHaveBeenCalledTimes(2);
        expect(probeQuota).not.toHaveBeenCalled();
    });
    it("probes built-in agy via probeAgyUsage and returns ok with weekly quota", async () => {
        const weekly = [{ provider: "Claude and GPT", usedPercent: 12.5, observedAt: 1_700_000_000_000 }];
        const probeAgy = vi.fn(async (_opts) => ({ kind: "ok", weekly }));
        const probeQuota = vi.fn(async () => undefined);
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli: async () => "/fake/agy",
            systemProxy: async () => ({}),
            probeAgyUsage: probeAgy,
            probeQuota,
        });
        const builtIn = manager.resolveById("default:agy", "agy");
        const view = await manager.probeOne(builtIn, true, true);
        expect(view.status).toBe("ok");
        expect(view.weekly).toEqual(weekly);
        expect(probeAgy).toHaveBeenCalledTimes(1);
        expect(probeAgy.mock.calls[0][0].builtIn).toBe(true);
        expect(probeQuota).not.toHaveBeenCalled();
    });
    it("rejects symlinked antigravity-oauth-token files in prepareForUse", async () => {
        const dirA = path.join(root, "agy-a");
        const dirB = path.join(root, "agy-b");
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
        const accA = await manager.upsert({ engine: "agy", name: "A", configDir: dirA });
        const accB = await manager.upsert({ engine: "agy", name: "B", configDir: dirB });
        const resolvedA = manager.resolveById(accA.id, "agy");
        const resolvedB = manager.resolveById(accB.id, "agy");
        writeFileSync(path.join(resolvedA.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "a" }));
        let linked = false;
        try {
            symlinkSync(path.join(resolvedA.effectiveDir, AGY_LEGACY_TOKEN_FILE), path.join(resolvedB.effectiveDir, AGY_LEGACY_TOKEN_FILE));
            linked = true;
        }
        catch {
            // Unprivileged Windows environments without Developer Mode cannot create file symlinks.
        }
        if (linked) {
            await expect(manager.prepareForUse(resolvedB)).rejects.toThrow(/符号链接/);
        }
        const dirC = path.join(root, "agy-c");
        mkdirSync(dirC, { recursive: true });
        const accC = await manager.upsert({ engine: "agy", name: "C", configDir: dirC });
        const resolvedC = manager.resolveById(accC.id, "agy");
        let hardLinked = false;
        try {
            linkSync(path.join(resolvedA.effectiveDir, AGY_LEGACY_TOKEN_FILE), path.join(resolvedC.effectiveDir, AGY_LEGACY_TOKEN_FILE));
            hardLinked = true;
        }
        catch {
            // Skip where filesystem does not permit hardlinks.
        }
        if (hardLinked) {
            await expect(manager.prepareForUse(resolvedC)).rejects.toThrow(/硬链接/);
        }
    });
    it("reserves ~/.gemini even when ANTIGRAVITY_CLI_CONFIG_DIR is overridden and respects defaultAgyDir", async () => {
        const overridden = path.join(root, "custom-default-agy");
        const explicitDefault = path.join(root, "bridge-agy-dir");
        const hostGemini = path.join(root, ".gemini");
        mkdirSync(overridden, { recursive: true });
        mkdirSync(explicitDefault, { recursive: true });
        mkdirSync(hostGemini, { recursive: true });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: { ANTIGRAVITY_CLI_CONFIG_DIR: overridden },
            defaultAgyDir: explicitDefault,
            findCli: async () => null,
            systemProxy: async () => ({}),
        });
        expect(manager.resolveById("default:agy", "agy")?.effectiveDir).toBe(path.resolve(explicitDefault));
        await expect(manager.upsert({ engine: "agy", name: "Host", configDir: hostGemini })).rejects.toThrow(/系统默认 Antigravity/);
        await expect(manager.upsert({ engine: "agy", name: "Override", configDir: overridden })).rejects.toThrow(/系统默认 Antigravity/);
    });
    it("clears cached weekly on changed/resetQuota and caches empty weekly [] on SUCCESS", async () => {
        const dir = path.join(root, "agy-cache");
        mkdirSync(dir, { recursive: true });
        const probeAgy = vi.fn(async (_opts) => ({ kind: "ok", weekly: [] }));
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli: async () => "/fake/agy",
            systemProxy: async () => ({}),
            probeAgyUsage: probeAgy,
        });
        const acc = await manager.upsert({ engine: "agy", name: "Cache", configDir: dir });
        const resolved = manager.resolveById(acc.id, "agy");
        const tokenPath = path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE);
        writeFileSync(tokenPath, JSON.stringify({ access_token: "t1" }));
        // SUCCESS with empty weekly [] should be cached and avoid re-probing within PROBE_CACHE_MS.
        const emptyView = await manager.probeOne(resolved, true, true);
        expect(emptyView.status).toBe("ok");
        expect(emptyView.weekly).toBeUndefined();
        expect(probeAgy).toHaveBeenCalledTimes(1);
        await manager.probeOne(resolved, true, false);
        expect(probeAgy).toHaveBeenCalledTimes(1);
        // Populate weekly, then verify markStatus(..., { resetQuota: true }) clears it.
        const weekly = [{ provider: "Gemini", usedPercent: 30, observedAt: 1_700_000_000_000 }];
        probeAgy.mockResolvedValueOnce({ kind: "ok", weekly });
        expect((await manager.probeOne(resolved, true, true)).weekly).toEqual(weekly);
        manager.markStatus(acc.id, "ok", undefined, { resetQuota: true });
        expect(manager.listViews().find((v) => v.id === acc.id)?.weekly).toBeUndefined();
        // Populate weekly again, then verify `changed` clears weekly while staying ok if token remains.
        probeAgy.mockResolvedValueOnce({ kind: "ok", weekly });
        expect((await manager.probeOne(resolved, true, true)).weekly).toEqual(weekly);
        probeAgy.mockResolvedValueOnce({ kind: "changed" });
        const changedOk = await manager.probeOne(resolved, true, true);
        expect(changedOk.status).toBe("ok");
        expect(changedOk.weekly).toBeUndefined();
        // When `changed` happens and the token was deleted, status becomes unauth.
        probeAgy.mockImplementationOnce(async () => {
            rmSync(tokenPath, { force: true });
            return { kind: "changed" };
        });
        const changedUnauth = await manager.probeOne(resolved, true, false);
        expect(changedUnauth.status).toBe("unauth");
        expect(changedUnauth.weekly).toBeUndefined();
        manager.dispose();
    });
    it("revalidates token on non-forced cache hits, guards mismatched tokenKey, and skips expired probeAll", async () => {
        const dir = path.join(root, "agy-reval");
        mkdirSync(dir, { recursive: true });
        const probeAgy = vi.fn(async (_opts) => ({ kind: "ok", weekly: [] }));
        const findCli = vi.fn(async () => "/fake/agy");
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli,
            systemProxy: async () => ({}),
            probeAgyUsage: probeAgy,
        });
        const acc = await manager.upsert({ engine: "agy", name: "Reval", configDir: dir });
        const resolved = manager.resolveById(acc.id, "agy");
        const tokenPath = path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE);
        writeFileSync(tokenPath, JSON.stringify({ access_token: "a" }));
        const weeklyA = [{ provider: "Gemini", usedPercent: 10, observedAt: 1_700_000_000_000 }];
        probeAgy.mockResolvedValueOnce({ kind: "ok", weekly: weeklyA });
        expect((await manager.probeOne(resolved, true, true)).weekly).toEqual(weeklyA);
        // Non-forced cache hit when token rotated: drops old weekly and re-probes.
        writeFileSync(tokenPath, JSON.stringify({ access_token: "b" }));
        const tokenB = (await readAgyTokenFile(resolved.effectiveDir, {}));
        const keyB = `${tokenB.fileName}:${tokenB.fingerprint}`;
        const weeklyB = [{ provider: "Gemini", usedPercent: 80, observedAt: 1_700_000_000_000 }];
        // Simulate a probe result tagged with stale tokenKey `wrong`: must not attach weeklyB to token B.
        probeAgy.mockResolvedValueOnce({ kind: "ok", weekly: weeklyB, tokenKey: `${AGY_LEGACY_TOKEN_FILE}:stale` });
        const mismatched = await manager.probeOne(resolved, true, false);
        expect(mismatched.status).toBe("ok");
        expect(mismatched.weekly).toBeUndefined();
        // Matching tokenKey stores weeklyB (and because mismatch skipped cache, non-forced re-probes).
        probeAgy.mockResolvedValueOnce({ kind: "ok", weekly: weeklyB, tokenKey: keyB });
        const matched = await manager.probeOne(resolved, true, false);
        expect(matched.status).toBe("ok");
        expect(matched.weekly).toEqual(weeklyB);
        // Deleting the token turns the next non-forced cache hit directly into unauth without spawning.
        const callsBeforeDelete = probeAgy.mock.calls.length;
        rmSync(tokenPath, { force: true });
        const deleted = await manager.probeOne(resolved, true, false);
        expect(deleted.status).toBe("unauth");
        expect(deleted.weekly).toBeUndefined();
        expect(probeAgy).toHaveBeenCalledTimes(callsBeforeDelete);
        // Expired deadlineAt stops probeAll from dispatching probes.
        const findCallsBefore = findCli.mock.calls.length;
        await manager.probeAll({ includeQuota: true, emit: false, force: true, deadlineAt: Date.now() - 10 });
        expect(findCli).toHaveBeenCalledTimes(findCallsBefore);
        manager.dispose();
    });
    it("verifies directory before reading token on non-forced cache hits and detects symlink swap / deletion", async () => {
        const dir = path.join(root, "agy-cache-dir");
        const otherDir = path.join(root, "agy-other-dir");
        mkdirSync(dir, { recursive: true });
        mkdirSync(otherDir, { recursive: true });
        const weekly = [{ provider: "Gemini", usedPercent: 25, observedAt: 1_700_000_000_000 }];
        const probeAgy = vi.fn(async (_opts) => ({ kind: "ok", weekly }));
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli: async () => "/fake/agy",
            systemProxy: async () => ({}),
            probeAgyUsage: probeAgy,
        });
        const acc = await manager.upsert({ engine: "agy", name: "SwapTarget", configDir: dir });
        const otherAcc = await manager.upsert({ engine: "agy", name: "Other", configDir: otherDir });
        const resolved = manager.resolveById(acc.id, "agy");
        const otherResolved = manager.resolveById(otherAcc.id, "agy");
        writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "own" }));
        writeFileSync(path.join(otherResolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "other" }));
        const initial = await manager.probeOne(resolved, true, true);
        expect(initial.status).toBe("ok");
        expect(initial.weekly).toEqual(weekly);
        probeAgy.mockClear();
        // Swapping the parent directory to a symlink pointing at another account must return conflict without probing.
        rmSync(dir, { recursive: true, force: true });
        let linked = false;
        try {
            symlinkSync(otherDir, dir, process.platform === "win32" ? "junction" : "dir");
            linked = true;
        }
        catch {
            // Skip symlink sub-check where filesystem permissions disallow directory links.
        }
        if (linked) {
            const swapped = await manager.probeOne(resolved, true, false);
            expect(swapped.status).toBe("conflict");
            expect(swapped.weekly).toBeUndefined();
            expect(probeAgy).not.toHaveBeenCalled();
            // Recovering to a real directory clears cached conflict on the next non-forced probe.
            rmSync(dir, { recursive: true, force: true });
            mkdirSync(resolved.effectiveDir, { recursive: true });
            writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "own" }));
            const recovered = await manager.probeOne(resolved, true, false);
            expect(recovered.status).toBe("ok");
            expect(probeAgy).toHaveBeenCalledTimes(1);
            probeAgy.mockClear();
        }
        else {
            mkdirSync(resolved.effectiveDir, { recursive: true });
            writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "own" }));
        }
        // Deleting the custom directory turns a non-forced cache hit into missing without probing.
        rmSync(dir, { recursive: true, force: true });
        const missing = await manager.probeOne(resolved, true, false);
        expect(missing.status).toBe("missing");
        expect(missing.weekly).toBeUndefined();
        expect(probeAgy).not.toHaveBeenCalled();
        manager.dispose();
    });
    it("forwards deadlineAt to probeQuota in probeAll and skips expired Codex/Claude/AGY quota probes", async () => {
        const codexDir = path.join(root, "codex-q");
        const claudeDir = path.join(root, "claude-q");
        const agyDir = path.join(root, "agy-q");
        mkdirSync(codexDir, { recursive: true });
        mkdirSync(claudeDir, { recursive: true });
        mkdirSync(agyDir, { recursive: true });
        const seenQuotaDeadlines = [];
        const seenAgyOpts = [];
        const probeQuota = vi.fn(async (_resolved, _executable, deadlineAt) => {
            seenQuotaDeadlines.push(deadlineAt);
            return undefined;
        });
        const probeAgy = vi.fn(async (opts) => {
            seenAgyOpts.push(opts);
            return { kind: "ok", weekly: [] };
        });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli: async () => "/fake/cli",
            systemProxy: async () => ({}),
            probeQuota,
            probeAgyUsage: probeAgy,
        });
        const codexAcc = await manager.upsert({ engine: "codex", name: "CodexQ", configDir: codexDir, sharedHome: false });
        const claudeAcc = await manager.upsert({ engine: "claude", name: "ClaudeQ", configDir: claudeDir });
        const agyAcc = await manager.upsert({ engine: "agy", name: "AgyQ", configDir: agyDir });
        const codexResolved = manager.resolveById(codexAcc.id, "codex");
        const claudeResolved = manager.resolveById(claudeAcc.id, "claude");
        const agyResolved = manager.resolveById(agyAcc.id, "agy");
        writeFileSync(path.join(codexResolved.effectiveDir, "auth.json"), JSON.stringify({ OPENAI_API_KEY: "sk-test" }));
        writeFileSync(path.join(claudeResolved.effectiveDir, ".credentials.json"), JSON.stringify({ claudeAiOauth: { accessToken: "tok" } }));
        writeFileSync(path.join(agyResolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "tok" }));
        const deadlineAt = Date.now() + 20_000;
        await manager.probeAll({ includeQuota: true, emit: false, force: true, deadlineAt });
        expect(seenQuotaDeadlines).toContain(deadlineAt);
        expect(seenAgyOpts.some((o) => !o.builtIn && o.deadlineAt === deadlineAt && Boolean(o.initialIdentity))).toBe(true);
        // Expired deadlineAt prevents createAccountQuotaProbe from launching Codex/Claude/AGY quota probes.
        const proxySpy = vi.fn(async () => ({}));
        const fetchSpy = vi.spyOn(globalThis, "fetch");
        try {
            const quotaFn = createAccountQuotaProbe(manager, {}, proxySpy);
            const expired = Date.now() - 10;
            expect(await quotaFn(codexResolved, "/fake/codex", expired)).toBeUndefined();
            expect(await quotaFn(claudeResolved, "/fake/claude", expired)).toBeUndefined();
            expect(await quotaFn(agyResolved, "/fake/agy", expired)).toBeUndefined();
            expect(fetchSpy).not.toHaveBeenCalled();
            expect(proxySpy).not.toHaveBeenCalled();
        }
        finally {
            fetchSpy.mockRestore();
        }
        // remove() runs assertIdleBeforeCommit inside config lock before mutating SQLite.
        await expect(manager.remove(agyAcc.id, {
            assertIdleBeforeCommit: () => {
                throw new Error("still busy");
            },
        })).rejects.toThrow("still busy");
        expect(manager.resolveById(agyAcc.id, "agy")).not.toBeNull();
        manager.dispose();
    });
    it("rejects ambiguous continue and sendOutside when custom agy dir overlaps built-in default even with inferred row.accountId", async () => {
        const sharedGemini = path.join(root, "shared-gemini");
        const sharedAppDir = path.join(sharedGemini, "antigravity-cli");
        const desktopDir = path.join(root, "desktop-agy");
        const cwd = path.join(root, "work");
        mkdirSync(sharedAppDir, { recursive: true });
        mkdirSync(desktopDir, { recursive: true });
        mkdirSync(cwd, { recursive: true });
        // Simulate a custom agy account saved before ANTIGRAVITY_CLI_CONFIG_DIR moved onto the same directory.
        store.ensureBuiltInAccount("agy", "default:agy", false);
        store.upsertAccount({
            id: "acc_custom",
            engine: "agy",
            name: "Custom",
            builtIn: false,
            isDefault: false,
            sharedHome: false,
            mainDir: "",
            configDir: sharedGemini,
        });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            defaultAgyDir: sharedAppDir,
            findCli: async () => null,
            systemProxy: async () => ({}),
        });
        // Discovery's non-strict helper infers "default:agy" on ambiguity; resume/sendOutside must NOT treat it as authoritative.
        expect(manager.matchByConfigDir("agy", sharedAppDir)).toBe("default:agy");
        expect(manager.matchByConfigDirStrict("agy", sharedAppDir).kind).toBe("ambiguous");
        const refOverlap = "agy:00000000-0000-4000-8000-000000000001";
        const refDesktop = "agy:00000000-0000-4000-8000-000000000002";
        expect(() => resolveAgyResumeAccount(manager, store, process.platform, refOverlap, sharedAppDir, undefined, "default:agy")).toThrow(/对应多个账号/);
        expect(resolveAgyResumeAccount(manager, store, process.platform, refDesktop, desktopDir, undefined, undefined)).toBeNull();
        expect(() => resolveAgyResumeAccount(manager, store, process.platform, refDesktop, desktopDir, undefined, "acc_deleted")).toThrow(/账号不存在/);
        const resumeSpy = vi.fn(async (_row, _settings, _target) => { });
        const sendSpy = vi.fn(async () => ({ turn: 1, started: true }));
        const host = {
            platform: process.platform,
            env: {},
            homedir: root,
            discovery: undefined,
            agy: { resume: resumeSpy, send: sendSpy },
            zcode: undefined,
            codexDaemons: undefined,
            codexDesktopQueue: undefined,
            zcodeHomes: undefined,
            zcodeHost: undefined,
            inboxConfirmMs: undefined,
            shouldProbeAgy: true,
            shouldProbeZcode: false,
            fail: (_code, message) => new Error(message ?? "failed"),
            probeCli: async () => ({ available: false, version: null }),
            findCli: async () => null,
            addressFor: () => null,
            firstCodexGate: () => undefined,
            awaitRow: async () => { },
            scheduleRefresh: () => { },
            setAgyNeedsUpdate: () => { },
            prepareAgyResume: (ref, configDir, explicitAccountId, rowAccountId, launch) => prepareAgyResume(manager, store, process.platform, ref, configDir, explicitAccountId, rowAccountId, launch),
        };
        const agyDriver = createDefaultHarnessDrivers(host).get("agy");
        const overlapRow = {
            engine: "agy",
            nativeId: "00000000-0000-4000-8000-000000000001",
            cwd,
            configDir: sharedAppDir,
            title: "Overlap",
            state: "idle",
            liveIn: "terminal",
            lastActivityAt: Date.now(),
            accountId: "default:agy",
        };
        await expect(agyDriver.continueSession({ ref: refOverlap }, overlapRow, 10_000)).rejects.toThrow(/对应多个账号/);
        await expect(agyDriver.sendOutside({ ref: refOverlap, text: "hello" }, overlapRow)).rejects.toThrow(/对应多个账号/);
        expect(resumeSpy).not.toHaveBeenCalled();
        expect(sendSpy).not.toHaveBeenCalled();
        const desktopRow = {
            engine: "agy",
            nativeId: "00000000-0000-4000-8000-000000000002",
            cwd,
            configDir: desktopDir,
            title: "Desktop",
            state: "idle",
            liveIn: "desktop",
            lastActivityAt: Date.now(),
        };
        await agyDriver.continueSession({ ref: refDesktop }, desktopRow, 10_000);
        expect(resumeSpy).toHaveBeenLastCalledWith(desktopRow, {}, undefined);
        await agyDriver.sendOutside({ ref: refDesktop, text: "hello" }, desktopRow);
        expect(resumeSpy).toHaveBeenCalledTimes(2);
        expect(resumeSpy).toHaveBeenLastCalledWith(desktopRow, {}, undefined);
        expect(sendSpy).toHaveBeenCalledWith(desktopRow.nativeId, "hello");
        manager.dispose();
    });
    it("returns conflict without invoking exec when agy parent dir is swapped during delayed systemProxy", async () => {
        const geminiDir = path.join(root, "agy-proxy-swap");
        const otherGemini = path.join(root, "agy-proxy-other");
        mkdirSync(geminiDir, { recursive: true });
        mkdirSync(otherGemini, { recursive: true });
        const execSpy = vi.fn((_cli, _args, _opts, cb) => {
            cb(null, JSON.stringify({ status: "SUCCESS", command: { name: "usage", data: { groups: [] } } }), "");
        });
        let swapDuringProxy = false;
        const systemProxy = vi.fn(async () => {
            if (swapDuringProxy) {
                swapDuringProxy = false;
                const displaced = path.join(root, "agy-proxy-displaced");
                renameSync(geminiDir, displaced);
                try {
                    symlinkSync(otherGemini, geminiDir, process.platform === "win32" ? "junction" : "dir");
                }
                catch {
                    mkdirSync(path.join(geminiDir, "antigravity-cli"), { recursive: true });
                    writeFileSync(path.join(geminiDir, "antigravity-cli", AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "swapped" }));
                }
            }
            return {};
        });
        const manager = new CliAccountManager({
            store,
            dataDir: path.join(root, "data"),
            homedir: root,
            env: {},
            findCli: async () => "/fake/agy",
            systemProxy,
            probeAgyUsage: (opts) => probeAgyUsage({ ...opts, exec: execSpy }),
        });
        const acc = await manager.upsert({ engine: "agy", name: "SwapProxy", configDir: geminiDir });
        const otherAcc = await manager.upsert({ engine: "agy", name: "OtherProxy", configDir: otherGemini });
        const resolved = manager.resolveById(acc.id, "agy");
        const otherResolved = manager.resolveById(otherAcc.id, "agy");
        writeFileSync(path.join(resolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "own" }));
        writeFileSync(path.join(otherResolved.effectiveDir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "other" }));
        swapDuringProxy = true;
        const view = await manager.probeOne(resolved, true, true);
        expect(view.status).toBe("conflict");
        expect(view.weekly).toBeUndefined();
        expect(execSpy).not.toHaveBeenCalled();
        manager.dispose();
    });
});
