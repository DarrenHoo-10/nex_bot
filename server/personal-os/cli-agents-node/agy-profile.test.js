import { existsSync, linkSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CLI_ACCOUNT_LIMITS, CLI_OP_TIMEOUT_MS } from "../../../shared/cli-agents.ts";
import { AGY_CREDENTIAL_FILES, AGY_LEGACY_TOKEN_FILE, AGY_MAX_TOKEN_BYTES, AGY_MODELS_TIMEOUT_MS, AGY_UNIFIED_MARKER_FILE, AGY_UNIFIED_TOKEN_FILE, AGY_USAGE_TIMEOUT_MS, agyIsolationEnv, allowAgyUnifiedLogin, parseAgyUsageOutput, probeAgyUsage, readAgyTokenFile, reverifyAgyDirIdentity, withAgyIsolatedHome, } from "./agy-profile.ts";
let root;
beforeEach(() => {
    root = mkdtempSync(path.join(os.tmpdir(), "agy-profile-test-"));
});
afterEach(() => {
    rmSync(root, { recursive: true, force: true });
});
describe("agy-profile helpers", () => {
    it("keeps timeouts bounded below shared CLI_OP_TIMEOUT_MS", () => {
        expect(AGY_USAGE_TIMEOUT_MS).toBeLessThan(CLI_OP_TIMEOUT_MS.account_probe);
        expect(AGY_MODELS_TIMEOUT_MS).toBe(Math.min(28_000, CLI_OP_TIMEOUT_MS.models - 2_000));
        expect(AGY_CREDENTIAL_FILES).toEqual([
            AGY_LEGACY_TOKEN_FILE,
            AGY_UNIFIED_TOKEN_FILE,
            AGY_UNIFIED_MARKER_FILE,
        ]);
    });
    it("builds agyIsolationEnv with default and preserved SSH_CONNECTION (case-insensitive on win32)", () => {
        expect(agyIsolationEnv("/g", "/g/antigravity-cli", {}, "linux")).toEqual({
            GEMINI_HOME: "/g",
            ANTIGRAVITY_CLI_CONFIG_DIR: "/g/antigravity-cli",
            AGY_CLI_FORCE_FILE_TOKEN_STORAGE: "1",
            AGY_ACP_FORCE_FILE_STORAGE: "1",
            SSH_CONNECTION: "127.0.0.1 0 127.0.0.1 0",
        });
        expect(agyIsolationEnv("C:\\g", "C:\\g\\antigravity-cli", { ssh_connection: "10.0.0.1 1 10.0.0.2 22" }, "win32").SSH_CONNECTION).toBe("10.0.0.1 1 10.0.0.2 22");
        expect(agyIsolationEnv("/g", "/g/antigravity-cli", { SSH_CONNECTION: "" }, "linux").SSH_CONNECTION).toBe("127.0.0.1 0 127.0.0.1 0");
    });
    it("evaluates allowAgyUnifiedLogin flags", () => {
        for (const val of [undefined, "", "1", "true", "TRUE", "on", " On "]) {
            const env = val === undefined ? {} : { AGY_UNIFIED_LOGIN: val };
            expect(allowAgyUnifiedLogin(env, "linux"), String(val)).toBe(true);
        }
        for (const val of ["0", "false", "off"]) {
            expect(allowAgyUnifiedLogin({ AGY_UNIFIED_LOGIN: val }, "linux"), val).toBe(false);
        }
        expect(allowAgyUnifiedLogin({ agy_unified_login: "false" }, "win32")).toBe(false);
        expect(allowAgyUnifiedLogin({ agy_unified_login: "false" }, "linux")).toBe(true);
    });
    it("reads legacy/unified token files without falling back past a unified marker", async () => {
        const dir = path.join(root, "app");
        mkdirSync(dir, { recursive: true });
        expect(await readAgyTokenFile(dir, {})).toBeNull();
        const legacyRaw = JSON.stringify({ access_token: "legacy" });
        writeFileSync(path.join(dir, AGY_LEGACY_TOKEN_FILE), legacyRaw);
        const legacy = await readAgyTokenFile(dir, {});
        expect(legacy).not.toBeNull();
        expect(legacy?.fileName).toBe(AGY_LEGACY_TOKEN_FILE);
        expect(legacy?.unified).toBe(false);
        expect(legacy?.raw).toBe(legacyRaw);
        expect(legacy?.fingerprint).toMatch(/^[0-9a-f]{64}$/);
        // Empty marker enables unified mode; missing unified token must NOT fall back to legacy.
        writeFileSync(path.join(dir, AGY_UNIFIED_MARKER_FILE), "");
        expect(await readAgyTokenFile(dir, {})).toBeNull();
        // Explicitly disabling unified login selects legacy again.
        expect((await readAgyTokenFile(dir, { AGY_UNIFIED_LOGIN: "0" }))?.unified).toBe(false);
        const unifiedRaw = JSON.stringify({ access_token: "unified" });
        writeFileSync(path.join(dir, AGY_UNIFIED_TOKEN_FILE), unifiedRaw);
        const unified = await readAgyTokenFile(dir, {});
        expect(unified?.fileName).toBe(AGY_UNIFIED_TOKEN_FILE);
        expect(unified?.unified).toBe(true);
        expect(unified?.fingerprint).not.toBe(legacy?.fingerprint);
    });
    it("rejects invalid JSON, empty, oversized, and symlinked token files", async () => {
        const dir = path.join(root, "bad");
        mkdirSync(dir, { recursive: true });
        const tokenPath = path.join(dir, AGY_LEGACY_TOKEN_FILE);
        for (const bad of ["", "{}", "{broken", "[]", "null", '"str"', "123", "{" + " ".repeat(AGY_MAX_TOKEN_BYTES) + "}"]) {
            writeFileSync(tokenPath, bad);
            expect(await readAgyTokenFile(dir, {}), `len=${bad.length}`).toBeNull();
        }
        const symDir = path.join(root, "sym");
        const targetDir = path.join(root, "target");
        mkdirSync(symDir, { recursive: true });
        mkdirSync(targetDir, { recursive: true });
        const realFile = path.join(targetDir, "tok.json");
        writeFileSync(realFile, JSON.stringify({ access_token: "ok" }));
        let linked = false;
        try {
            symlinkSync(realFile, path.join(symDir, AGY_LEGACY_TOKEN_FILE));
            linked = true;
        }
        catch {
            // Unprivileged Windows environments without Developer Mode cannot create file symlinks.
        }
        if (linked) {
            expect(await readAgyTokenFile(symDir, {})).toBeNull();
        }
        // Hardlinked token file must be rejected.
        const hardDir = path.join(root, "hard");
        mkdirSync(hardDir, { recursive: true });
        let hardLinked = false;
        try {
            linkSync(realFile, path.join(hardDir, AGY_LEGACY_TOKEN_FILE));
            hardLinked = true;
        }
        catch {
            // Skip where filesystem does not permit hardlinks.
        }
        if (hardLinked) {
            expect(await readAgyTokenFile(hardDir, {})).toBeNull();
        }
        // Invalid marker (directory or symlink) must return null without falling back to legacy.
        const dirMarkerProfile = path.join(root, "dir-marker");
        mkdirSync(path.join(dirMarkerProfile, AGY_UNIFIED_MARKER_FILE), { recursive: true });
        writeFileSync(path.join(dirMarkerProfile, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "legacy" }));
        expect(await readAgyTokenFile(dirMarkerProfile, {})).toBeNull();
        const symMarkerProfile = path.join(root, "sym-marker");
        mkdirSync(symMarkerProfile, { recursive: true });
        writeFileSync(path.join(symMarkerProfile, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "legacy" }));
        let markerLinked = false;
        try {
            symlinkSync(realFile, path.join(symMarkerProfile, AGY_UNIFIED_MARKER_FILE));
            markerLinked = true;
        }
        catch {
            // Unprivileged Windows environments without Developer Mode cannot create file symlinks.
        }
        if (markerLinked) {
            expect(await readAgyTokenFile(symMarkerProfile, {})).toBeNull();
        }
    });
    it("short-circuits withAgyIsolatedHome when no token exists", async () => {
        const dir = path.join(root, "empty");
        mkdirSync(dir, { recursive: true });
        const fn = vi.fn(async () => "ran");
        const res = await withAgyIsolatedHome({ appDataDir: dir, baseEnv: {} }, fn);
        expect(res).toEqual({ kind: "no_token" });
        expect(fn).not.toHaveBeenCalled();
    });
    it("stages token in a private temp HOME, preserves MISE_* and dual-case proxy, detects changes, and cleans up", async () => {
        const dir = path.join(root, "profile");
        mkdirSync(dir, { recursive: true });
        const raw = JSON.stringify({ access_token: "abc" });
        writeFileSync(path.join(dir, AGY_UNIFIED_MARKER_FILE), "");
        writeFileSync(path.join(dir, AGY_UNIFIED_TOKEN_FILE), raw);
        let capturedHome = "";
        const okRes = await withAgyIsolatedHome({
            appDataDir: dir,
            platform: "linux",
            baseEnv: {
                HOME: "/real/home",
                XDG_CONFIG_HOME: "/real/cfg",
                GEMINI_API_KEY: "leak",
                ANTIGRAVITY_CLI_CONFIG_DIR: "/host/agy",
                ANTIGRAVITY_GEMINI_DIR: "/host/gemini",
                AGY_ACP_ENABLE_OAUTH: "1",
                KEEP: "yes",
            },
            proxyEnv: {
                HTTP_PROXY: "http://127.0.0.1:7890",
                http_proxy: "http://127.0.0.1:7890",
            },
        }, async ({ home, logFile, env, token }) => {
            capturedHome = home;
            expect(existsSync(home)).toBe(true);
            expect(logFile).toBe(path.join(home, "agy.log"));
            expect(token.unified).toBe(true);
            const stagedToken = path.join(home, ".gemini", "antigravity-cli", AGY_UNIFIED_TOKEN_FILE);
            const stagedMarker = path.join(home, ".gemini", "antigravity-cli", AGY_UNIFIED_MARKER_FILE);
            expect(readFileSync(stagedToken, "utf8")).toBe(raw);
            expect(readFileSync(stagedMarker, "utf8")).toBe("");
            if (process.platform !== "win32") {
                expect(statSync(home).mode & 0o777).toBe(0o700);
                expect(statSync(stagedToken).mode & 0o777).toBe(0o600);
                expect(statSync(stagedMarker).mode & 0o777).toBe(0o600);
            }
            expect(env.HOME).toBe(home);
            expect(env.USERPROFILE).toBe(home);
            expect(env.AGY_CLI_FORCE_FILE_TOKEN_STORAGE).toBe("1");
            expect(env.AGY_ACP_FORCE_FILE_STORAGE).toBe("1");
            expect(env.SSH_CONNECTION).toBe("127.0.0.1 0 127.0.0.1 0");
            expect(env.AGY_CLI_DISABLE_AUTO_UPDATE).toBe("true");
            expect(env.MISE_CONFIG_DIR).toBe("/real/cfg/mise");
            expect(env.MISE_DATA_DIR).toBe("/real/home/.local/share/mise");
            expect(env.HTTP_PROXY).toBe("http://127.0.0.1:7890");
            expect(env.http_proxy).toBe("http://127.0.0.1:7890");
            expect(env.GEMINI_API_KEY).toBeUndefined();
            expect(env.ANTIGRAVITY_CLI_CONFIG_DIR).toBeUndefined();
            expect(env.ANTIGRAVITY_GEMINI_DIR).toBeUndefined();
            expect(env.AGY_ACP_ENABLE_OAUTH).toBeUndefined();
            expect(env.KEEP).toBe("yes");
            return 42;
        });
        expect(okRes).toMatchObject({ kind: "ok", value: 42 });
        if (okRes.kind === "ok")
            expect(okRes.tokenKey).toMatch(new RegExp(`^${AGY_UNIFIED_TOKEN_FILE}:[0-9a-f]{64}$`));
        expect(existsSync(capturedHome)).toBe(false);
        // Windows case-collision check: preserve both HTTP_PROXY and http_proxy while clearing stale mixed-case keys.
        const winRes = await withAgyIsolatedHome({
            appDataDir: dir,
            platform: "win32",
            baseEnv: { UserProfile: "C:\\Users\\Alice", Http_Proxy: "http://127.0.0.1:1" },
            proxyEnv: { HTTP_PROXY: "http://127.0.0.1:7890", http_proxy: "http://127.0.0.1:7890" },
        }, async ({ home, env }) => {
            expect(env.USERPROFILE).toBe(home);
            expect(env.UserProfile).toBeUndefined();
            expect(env.Http_Proxy).toBeUndefined();
            expect(env.HTTP_PROXY).toBe("http://127.0.0.1:7890");
            expect(env.http_proxy).toBe("http://127.0.0.1:7890");
            return "win";
        });
        expect(winRes).toMatchObject({ kind: "ok", value: "win" });
        // Token rotation mid-execution returns `changed` and still removes temp HOME.
        let changedHome = "";
        const changedRes = await withAgyIsolatedHome({ appDataDir: dir, baseEnv: {} }, async ({ home }) => {
            changedHome = home;
            writeFileSync(path.join(dir, AGY_UNIFIED_TOKEN_FILE), JSON.stringify({ access_token: "rotated" }));
            return "stale";
        });
        expect(changedRes).toMatchObject({ kind: "changed" });
        if (changedRes.kind === "changed") {
            expect(changedRes.tokenKey).toMatch(new RegExp(`^${AGY_UNIFIED_TOKEN_FILE}:[0-9a-f]{64}$`));
        }
        expect(existsSync(changedHome)).toBe(false);
    });
    it("parses nested agy usage --json output and rejects non-SUCCESS payloads", () => {
        const sample = JSON.stringify({
            status: "SUCCESS",
            command: {
                name: "usage",
                data: {
                    groups: [
                        {
                            name: "Gemini Models",
                            buckets: [
                                { id: "gemini-daily", window: "daily", remaining_fraction: 0.1, reset_time: "2026-12-20T00:00:00Z" },
                                { id: "gemini-weekly", window: "weekly", remaining_fraction: 0.6079, reset_time: "2026-12-20T15:48:31Z" },
                                { id: "gemini-weekly-second", window: "weekly", remaining_fraction: 0.1 },
                            ],
                        },
                        {
                            name: "Claude and GPT models",
                            buckets: [
                                { id: "3p-weekly", window: "weekly", remaining_fraction: 1, reset_time: "1970-01-01T00:00:00Z" },
                            ],
                        },
                        {
                            buckets: [
                                { id: "gemini-weekly", window: "weekly", remaining_fraction: 0.5 },
                                { id: "GEMINI-WEEKLY", window: "weekly", remaining_fraction: 0.2 },
                            ],
                        },
                    ],
                },
            },
        });
        const parsed = parseAgyUsageOutput(sample, 1_700_000_000_000);
        expect(parsed).toEqual([
            {
                provider: "Gemini",
                usedPercent: 39.21,
                resetsAt: Date.parse("2026-12-20T15:48:31Z"),
                observedAt: 1_700_000_000_000,
            },
            {
                provider: "Claude and GPT",
                usedPercent: 0,
                observedAt: 1_700_000_000_000,
            },
            {
                provider: "Gemini",
                usedPercent: 50,
                observedAt: 1_700_000_000_000,
            },
        ]);
        expect(parsed?.[1].resetsAt).toBeUndefined();
        // Preserves groups sharing the first 64 chars and unnamed/id-less groups; drops unsafe timestamps & out-of-range fractions.
        const prefix = "a".repeat(CLI_ACCOUNT_LIMITS.provider);
        const edgeSample = JSON.stringify({
            status: "SUCCESS",
            command: {
                name: "usage",
                data: {
                    groups: [
                        { name: `${prefix}-one`, buckets: [{ window: "weekly", remaining_fraction: 0.75, reset_time: 1e20 }] },
                        { name: `${prefix}-two`, buckets: [{ window: "weekly", remaining_fraction: 0.25 }] },
                        { buckets: [{ window: "weekly", remaining_fraction: 0.6 }] },
                        { buckets: [{ window: "weekly", remaining_fraction: 0.4 }] },
                        {
                            name: "OutOfRange",
                            buckets: [
                                { window: "weekly", remaining_fraction: -0.1 },
                                { window: "weekly", remaining_fraction: 1.5 },
                            ],
                        },
                    ],
                },
            },
        });
        expect(parseAgyUsageOutput(edgeSample, 1_700_000_000_000)).toEqual([
            { provider: prefix, usedPercent: 25, observedAt: 1_700_000_000_000 },
            { provider: prefix, usedPercent: 75, observedAt: 1_700_000_000_000 },
            { usedPercent: 40, observedAt: 1_700_000_000_000 },
            { usedPercent: 60, observedAt: 1_700_000_000_000 },
        ]);
        expect(parseAgyUsageOutput(JSON.stringify({ status: "ERROR", command: { name: "usage", data: { groups: [] } } }))).toBeNull();
        expect(parseAgyUsageOutput(JSON.stringify({ status: "SUCCESS", command: { name: "other", data: { groups: [] } } }))).toBeNull();
        expect(parseAgyUsageOutput(JSON.stringify({ status: "SUCCESS", command: { name: "usage", data: {} } }))).toBeNull();
        expect(parseAgyUsageOutput("not json")).toBeNull();
    });
    it("keeps host HOME for built-in probeAgyUsage and never passes --gemini-dir", async () => {
        const seenArgs = [];
        const seenEnvs = [];
        const execImpl = (_cli, args, opts, cb) => {
            seenArgs.push(args);
            seenEnvs.push(opts.env);
            if (seenArgs.length === 1) {
                cb(null, JSON.stringify({
                    status: "SUCCESS",
                    command: { name: "usage", data: { groups: [] } },
                }), "");
                return;
            }
            cb(new Error("exit 1"), "", "Error: Please sign in to view account usage.");
        };
        const exec = vi.fn(execImpl);
        const ok = await probeAgyUsage({
            executable: "agy",
            appDataDir: path.join(root, "unused"),
            builtIn: true,
            platform: "linux",
            baseEnv: { HOME: "/host/home", USERPROFILE: "/host/home" },
            proxyEnv: { HTTP_PROXY: "http://127.0.0.1:7890", http_proxy: "http://127.0.0.1:7890" },
            exec,
        });
        expect(ok).toEqual({ kind: "ok", weekly: [] });
        expect(seenArgs[0][0]).toBe("--log-file");
        expect(seenArgs[0].slice(2)).toEqual(["usage", "--json"]);
        expect(seenArgs[0]).not.toContain("--gemini-dir");
        expect(seenArgs[0]).not.toContain("--app-data-dir");
        expect(seenEnvs[0]?.HOME).toBe("/host/home");
        expect(seenEnvs[0]?.AGY_CLI_FORCE_FILE_TOKEN_STORAGE).toBeUndefined();
        expect(seenEnvs[0]?.AGY_ACP_FORCE_FILE_STORAGE).toBeUndefined();
        expect(seenEnvs[0]?.SSH_CONNECTION).toBeUndefined();
        expect(seenEnvs[0]?.AGY_CLI_DISABLE_AUTO_UPDATE).toBe("true");
        expect(seenEnvs[0]?.HTTP_PROXY).toBe("http://127.0.0.1:7890");
        expect(seenEnvs[0]?.http_proxy).toBe("http://127.0.0.1:7890");
        const unauth = await probeAgyUsage({
            executable: "agy",
            appDataDir: path.join(root, "unused"),
            builtIn: true,
            baseEnv: {},
            exec,
        });
        expect(unauth).toEqual({ kind: "unauth" });
    });
    it("stops retrying after changed when deadline budget is exhausted and returns conflict when verifyDir rejects", async () => {
        const dir = path.join(root, "budget-profile");
        mkdirSync(dir, { recursive: true });
        writeFileSync(path.join(dir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "v1" }));
        const execConflict = vi.fn((_cli, _args, _opts, cb) => cb(null, "", ""));
        const conflict = await probeAgyUsage({
            executable: "agy",
            appDataDir: dir,
            builtIn: false,
            baseEnv: {},
            verifyDir: async () => { throw new Error("conflict"); },
            exec: execConflict,
        });
        expect(conflict).toEqual({ kind: "conflict" });
        expect(execConflict).not.toHaveBeenCalled();
        let now = 1_700_000_000_000;
        const nowSpy = vi.spyOn(Date, "now").mockImplementation(() => now);
        try {
            const exec = vi.fn((_cli, _args, _opts, cb) => {
                writeFileSync(path.join(dir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "v2" }));
                now += 4_500;
                cb(null, JSON.stringify({ status: "SUCCESS", command: { name: "usage", data: { groups: [] } } }), "");
            });
            const res = await probeAgyUsage({
                executable: "agy",
                appDataDir: dir,
                builtIn: false,
                baseEnv: {},
                timeoutMs: 5_000,
                deadlineAt: now + 5_000,
                exec,
            });
            expect(res).toMatchObject({ kind: "changed" });
            expect(exec).toHaveBeenCalledTimes(1);
        }
        finally {
            nowSpy.mockRestore();
        }
    });
    it("skips exec when verifyDir consumes the entire deadline budget and detects identity drift", async () => {
        const dir = path.join(root, "prep-budget");
        mkdirSync(dir, { recursive: true });
        writeFileSync(path.join(dir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "v1" }));
        let now = 1_700_000_000_000;
        const nowSpy = vi.spyOn(Date, "now").mockImplementation(() => now);
        try {
            const exec = vi.fn((_cli, _args, _opts, cb) => cb(null, "", ""));
            const res = await probeAgyUsage({
                executable: "agy",
                appDataDir: dir,
                builtIn: false,
                baseEnv: {},
                timeoutMs: 5_000,
                deadlineAt: now + 5_000,
                verifyDir: async () => {
                    now += 4_800;
                },
                exec,
            });
            expect(res).toMatchObject({ kind: "failed" });
            expect(exec).not.toHaveBeenCalled();
        }
        finally {
            nowSpy.mockRestore();
        }
        let calls = 0;
        const drift = await withAgyIsolatedHome({
            appDataDir: dir,
            baseEnv: {},
            verifyDir: async () => {
                calls += 1;
                return {
                    geminiReal: root,
                    effectiveReal: dir,
                    geminiFsId: "1:10",
                    effectiveFsId: calls === 1 ? "1:20" : "1:21",
                };
            },
        }, async () => "ok");
        expect(drift).toEqual({ kind: "conflict" });
    });
    it("reuses initialIdentity on attempt 0 while re-verifying post-exec and on changed retries, and skips expired probes", async () => {
        const geminiDir = path.join(root, "initial-id-gemini");
        const dir = path.join(geminiDir, "antigravity-cli");
        mkdirSync(dir, { recursive: true });
        writeFileSync(path.join(dir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "v1" }));
        const geminiReal = realpathSync(geminiDir);
        const effectiveReal = realpathSync(dir);
        const geminiSt = statSync(geminiReal);
        const effectiveSt = statSync(effectiveReal);
        const identity = {
            geminiReal,
            effectiveReal,
            ...(geminiSt.ino > 0 ? { geminiFsId: `${geminiSt.dev}:${geminiSt.ino}` } : {}),
            ...(effectiveSt.ino > 0 ? { effectiveFsId: `${effectiveSt.dev}:${effectiveSt.ino}` } : {}),
        };
        expect(await reverifyAgyDirIdentity(dir, identity)).toBe(true);
        // Already expired deadlineAt skips both verifyDir and exec.
        const verifyExpired = vi.fn(async () => identity);
        const execExpired = vi.fn((_cli, _args, _opts, cb) => cb(null, "", ""));
        expect(await probeAgyUsage({
            executable: "agy",
            appDataDir: dir,
            builtIn: false,
            baseEnv: {},
            deadlineAt: Date.now() - 10,
            verifyDir: verifyExpired,
            exec: execExpired,
        })).toEqual({ kind: "failed" });
        expect(await probeAgyUsage({
            executable: "agy",
            appDataDir: dir,
            builtIn: true,
            baseEnv: {},
            deadlineAt: Date.now() - 10,
            exec: execExpired,
        })).toEqual({ kind: "failed" });
        expect(verifyExpired).not.toHaveBeenCalled();
        expect(execExpired).not.toHaveBeenCalled();
        // Passing initialIdentity skips only the pre-exec verifyDir on attempt 0; post-exec verifyDir still runs.
        const verifyOnce = vi.fn(async () => identity);
        const execOk = vi.fn((_cli, _args, _opts, cb) => {
            cb(null, JSON.stringify({ status: "SUCCESS", command: { name: "usage", data: { groups: [] } } }), "");
        });
        const okRes = await probeAgyUsage({
            executable: "agy",
            appDataDir: dir,
            builtIn: false,
            baseEnv: {},
            initialIdentity: identity,
            verifyDir: verifyOnce,
            exec: execOk,
        });
        expect(okRes).toMatchObject({ kind: "ok", weekly: [], postVerified: true });
        expect(verifyOnce).toHaveBeenCalledTimes(1);
        // On a changed retry (attempt 1), verifyDir runs before AND after exec (post-0 + pre-1 + post-1 = 3).
        const verifyRetry = vi.fn(async () => identity);
        let execCalls = 0;
        const execRetry = vi.fn((_cli, _args, _opts, cb) => {
            execCalls += 1;
            if (execCalls === 1) {
                writeFileSync(path.join(dir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "v2" }));
            }
            cb(null, JSON.stringify({ status: "SUCCESS", command: { name: "usage", data: { groups: [] } } }), "");
        });
        const retryRes = await probeAgyUsage({
            executable: "agy",
            appDataDir: dir,
            builtIn: false,
            baseEnv: {},
            initialIdentity: identity,
            verifyDir: verifyRetry,
            exec: execRetry,
        });
        expect(retryRes).toMatchObject({ kind: "ok", weekly: [], postVerified: true });
        expect(verifyRetry).toHaveBeenCalledTimes(3);
        // Swapping parent dir before withAgyIsolatedHome runs causes lightweight reverify to reject with conflict.
        const otherGemini = path.join(root, "other-id-gemini");
        mkdirSync(path.join(otherGemini, "antigravity-cli"), { recursive: true });
        writeFileSync(path.join(otherGemini, "antigravity-cli", AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "evil" }));
        renameSync(geminiDir, path.join(root, "old-id-gemini"));
        try {
            symlinkSync(otherGemini, geminiDir, process.platform === "win32" ? "junction" : "dir");
        }
        catch {
            mkdirSync(dir, { recursive: true });
            writeFileSync(path.join(dir, AGY_LEGACY_TOKEN_FILE), JSON.stringify({ access_token: "evil" }));
        }
        expect(await reverifyAgyDirIdentity(dir, identity)).toBe(false);
        const execNever = vi.fn((_cli, _args, _opts, cb) => cb(null, "", ""));
        expect(await probeAgyUsage({
            executable: "agy",
            appDataDir: dir,
            builtIn: false,
            baseEnv: {},
            initialIdentity: identity,
            exec: execNever,
        })).toEqual({ kind: "conflict" });
        expect(execNever).not.toHaveBeenCalled();
    });
});
