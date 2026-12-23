// Per-device CLI account registry, directory resolution, status checks,
// and environment builders for Codex, Claude Code, and Antigravity CLI.
import { randomBytes } from "node:crypto";
import { existsSync, realpathSync } from "node:fs";
import { lstat, mkdir, readFile, realpath, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { CLI_ACCOUNT_ENGINES, CLI_ACCOUNT_LIMITS, defaultCliAccountId, isCliAccountEngine, } from "../../../shared/cli-agents.ts";
import { execCli } from "../../procs.ts";
import { HOST_AUTH_STRIP_ENV_VARS, assignEnvVars, getEnvVar, stripEnvVars, } from "./account-env.ts";
import { AGY_CREDENTIAL_FILES, AGY_USAGE_TIMEOUT_MS, agyIsolationEnv, probeAgyUsage, readAgyTokenFile, remainingTimeoutMs, sameAgyDirIdentity, } from "./agy-profile.ts";
import { CodexShadowHomeError, codexShadowLaunchArgs, materializeCodexShadowHome, normalizeFsKey, resolveCodexHomeLayout, } from "./codex-shadow-home.ts";
import { systemProxyEnvironment } from "./system-proxy.ts";
export { HOST_AUTH_STRIP_ENV_VARS, assignEnvVars, stripEnvVars, sameAgyDirIdentity };
/** Host Claude Code session env vars that must not leak into spawned Claude accounts. */
export const CLAUDE_STRIP_ENV_VARS = [
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_DESKTOP_APP_VERSION",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_AGENT_SDK_VERSION",
    "ELECTRON_RUN_AS_NODE",
];
const PRIVATE_CREDENTIAL_FILES = [
    "auth.json",
    ".credentials.json",
    "oauth_creds.json",
    "credentials.json",
    ...AGY_CREDENTIAL_FILES,
];
const AGY_CREDENTIAL_FILE_SET = new Set(AGY_CREDENTIAL_FILES);
const WINDOWS_RESERVED_NAME = /^(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$)(?:\..*)?$/i;
const PROBE_CACHE_MS = 5 * 60_000;
const PROBE_CONCURRENCY = 3;
function assertSafeLocalDir(raw, homedir, platform) {
    const trimmed = raw.trim();
    // oxlint-disable-next-line eslint/no-control-regex
    if (!trimmed || /[\0-\x1f\x7f]/.test(trimmed)) {
        throw new AccountConfigError("invalid", "目录路径无效");
    }
    if (/^[\\/]{2}/.test(trimmed)) {
        throw new AccountConfigError("invalid", "不支持网络路径或设备路径");
    }
    const expanded = expandTilde(trimmed, homedir, platform);
    const api = platform === "win32" ? path.win32 : path.posix;
    if (!api.isAbsolute(expanded)) {
        throw new AccountConfigError("invalid", "请输入本机绝对路径");
    }
    const resolved = api.resolve(expanded);
    if (/^[\\/]{2}/.test(resolved)) {
        throw new AccountConfigError("invalid", "不支持网络路径或设备路径");
    }
    if (platform === "win32") {
        if (!/^[A-Za-z]:[\\/]/.test(resolved) || resolved.slice(2).includes(":")) {
            throw new AccountConfigError("invalid", "目录路径无效");
        }
        const segments = resolved.slice(3).split(/[\\/]+/).filter(Boolean);
        if (segments.some((seg) => WINDOWS_RESERVED_NAME.test(seg))) {
            throw new AccountConfigError("invalid", "目录路径包含系统保留名称");
        }
    }
    return resolved;
}
function isFsMissingError(err) {
    const code = err?.code;
    return code === "ENOENT" || code === "ENOTDIR";
}
/** Resolves the realpath of the deepest existing ancestor + remaining suffix + optional device/inode identity. */
async function canonicalDirIdentity(target, platform) {
    const api = platform === "win32" ? path.win32 : path.posix;
    let current = api.resolve(target);
    const tail = [];
    let fsId;
    try {
        const targetStat = await stat(current);
        if (targetStat.ino > 0)
            fsId = `${targetStat.dev}:${targetStat.ino}`;
    }
    catch (err) {
        if (!isFsMissingError(err)) {
            throw new AccountConfigError("conflict", "无法校验账号目录状态");
        }
    }
    while (true) {
        try {
            const real = await realpath(current);
            const joined = tail.length ? api.join(real, ...tail.reverse()) : real;
            return { key: normalizeFsKey(joined, platform), fsId };
        }
        catch (err) {
            if (!isFsMissingError(err)) {
                throw new AccountConfigError("conflict", "无法校验账号目录真实路径");
            }
            const parent = api.dirname(current);
            if (parent === current)
                break;
            tail.push(api.basename(current));
            current = parent;
        }
    }
    return { key: normalizeFsKey(target, platform), fsId };
}
function identitiesMatch(a, b) {
    if (a.key === b.key)
        return true;
    return Boolean(a.fsId && b.fsId && a.fsId === b.fsId);
}
export class AccountConfigError extends Error {
    code;
    constructor(code, message) {
        super(message);
        this.code = code;
    }
}
export function expandTilde(value, homedir, platform) {
    const api = platform === "win32" ? path.win32 : path.posix;
    const trimmed = value.trim();
    if (trimmed === "~")
        return homedir;
    if (trimmed.startsWith("~/") || trimmed.startsWith("~\\")) {
        return api.join(homedir, trimmed.slice(2));
    }
    return trimmed;
}
function defaultEngineDir(engine, homedir, env, platform, defaultAgyDir) {
    const api = platform === "win32" ? path.win32 : path.posix;
    if (engine === "codex") {
        return env.CODEX_HOME?.trim() ? api.resolve(env.CODEX_HOME.trim()) : api.join(homedir, ".codex");
    }
    if (engine === "claude") {
        return env.CLAUDE_CONFIG_DIR?.trim() ? api.resolve(env.CLAUDE_CONFIG_DIR.trim()) : api.join(homedir, ".claude");
    }
    if (defaultAgyDir?.trim())
        return api.resolve(defaultAgyDir.trim());
    const envAgy = getEnvVar(env, "ANTIGRAVITY_CLI_CONFIG_DIR", platform)?.trim();
    return envAgy
        ? api.resolve(envAgy)
        : api.join(homedir, ".gemini", "antigravity-cli");
}
function compactDirLabel(raw, homedir, platform) {
    const trimmed = raw.trim();
    if (!trimmed)
        return "";
    const homeNorm = normalizeFsKey(homedir, platform);
    const resolved = expandTilde(trimmed, homedir, platform);
    const norm = normalizeFsKey(resolved, platform);
    if (norm === homeNorm)
        return "~";
    const prefix = homeNorm + (platform === "win32" ? "\\" : "/");
    if (norm.startsWith(prefix)) {
        const rest = resolved.slice(resolved.length - (norm.length - prefix.length));
        return `~/${rest.replace(/\\/g, "/")}`;
    }
    return trimmed;
}
function safeRealPath(dir) {
    try {
        return realpathSync(dir);
    }
    catch {
        return dir;
    }
}
export class CliAccountManager {
    options;
    platform;
    homedir;
    env;
    runtime = new Map();
    inFlightProbes = new Map();
    accountVersions = new Map();
    probeSeq = new Map();
    configLock = Promise.resolve();
    resolvedCache = null;
    disposed = false;
    pathApi;
    constructor(options) {
        this.options = options;
        this.platform = options.platform ?? process.platform;
        this.homedir = options.homedir ?? os.homedir();
        this.env = options.env ?? process.env;
        this.pathApi = this.platform === "win32" ? path.win32 : path.posix;
        for (const engine of CLI_ACCOUNT_ENGINES) {
            this.options.store.ensureBuiltInAccount(engine, defaultCliAccountId(engine), engine === "codex");
        }
    }
    /** Marks this manager disposed so in-flight probes stop touching SQLite or emitting updates. */
    dispose() {
        this.disposed = true;
    }
    /** Execution context shared with auxiliary probes (such as `createAccountQuotaProbe`). */
    probeContext() {
        return {
            platform: this.platform,
            env: this.env,
            systemProxy: this.options.systemProxy,
        };
    }
    managedRoot(engine, id, leaf) {
        return this.pathApi.join(this.options.dataDir, "cli-accounts", engine, id, leaf);
    }
    resolveRow(row) {
        const engine = row.engine;
        if (engine === "codex") {
            if (row.builtIn) {
                const dir = defaultEngineDir("codex", this.homedir, this.env, this.platform);
                const layout = resolveCodexHomeLayout({ sharedHome: dir, platform: this.platform });
                return {
                    row,
                    effectiveDir: layout.effectiveHomePath,
                    codexLayout: layout,
                    continuationKey: layout.continuationKey,
                    dirLabel: compactDirLabel(dir, this.homedir, this.platform),
                    managed: false,
                };
            }
            if (row.sharedHome) {
                const sharedHome = row.mainDir.trim()
                    ? expandTilde(row.mainDir, this.homedir, this.platform)
                    : defaultEngineDir("codex", this.homedir, this.env, this.platform);
                const managed = !row.configDir.trim();
                const shadowHome = managed
                    ? this.managedRoot("codex", row.id, "shadow")
                    : expandTilde(row.configDir, this.homedir, this.platform);
                const layout = resolveCodexHomeLayout({ sharedHome, shadowHome, platform: this.platform });
                return {
                    row,
                    effectiveDir: layout.effectiveHomePath,
                    codexLayout: layout,
                    continuationKey: layout.continuationKey,
                    dirLabel: managed ? "" : compactDirLabel(row.configDir, this.homedir, this.platform),
                    managed,
                };
            }
            const managed = !row.configDir.trim();
            const dir = managed
                ? this.managedRoot("codex", row.id, "home")
                : expandTilde(row.configDir, this.homedir, this.platform);
            const layout = resolveCodexHomeLayout({ sharedHome: dir, platform: this.platform });
            return {
                row,
                effectiveDir: layout.effectiveHomePath,
                codexLayout: layout,
                continuationKey: layout.continuationKey,
                dirLabel: managed ? "" : compactDirLabel(row.configDir, this.homedir, this.platform),
                managed,
            };
        }
        if (engine === "claude") {
            const managed = !row.builtIn && !row.configDir.trim();
            const effectiveDir = row.builtIn
                ? defaultEngineDir("claude", this.homedir, this.env, this.platform)
                : managed
                    ? this.managedRoot("claude", row.id, "home")
                    : this.pathApi.resolve(expandTilde(row.configDir, this.homedir, this.platform));
            // Use realpath only for continuation key so symlinks share resume group,
            // while keeping the literal path for spawn/Keychain lookup.
            const canonical = safeRealPath(effectiveDir);
            return {
                row,
                effectiveDir,
                continuationKey: `claude:home:${normalizeFsKey(canonical, this.platform)}`,
                dirLabel: managed ? "" : compactDirLabel(effectiveDir, this.homedir, this.platform),
                managed,
            };
        }
        // Antigravity CLI: 1.5 joins `--app-data-dir` beneath `--gemini-dir`. Non-built-in
        // profiles set AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1 (1.5.16+) plus legacy
        // AGY_ACP_FORCE_FILE_STORAGE=1 and SSH_CONNECTION (1.5.15) to avoid the OS keychain.
        if (row.builtIn) {
            const effectiveDir = defaultEngineDir("agy", this.homedir, this.env, this.platform, this.options.defaultAgyDir);
            return {
                row,
                effectiveDir,
                continuationKey: `agy:home:${normalizeFsKey(effectiveDir, this.platform)}`,
                dirLabel: compactDirLabel(effectiveDir, this.homedir, this.platform),
                managed: false,
            };
        }
        const managed = !row.configDir.trim();
        const agyGeminiDir = managed
            ? this.managedRoot("agy", row.id, "home")
            : this.pathApi.resolve(expandTilde(row.configDir, this.homedir, this.platform));
        const effectiveDir = this.pathApi.join(agyGeminiDir, "antigravity-cli");
        return {
            row,
            effectiveDir,
            agyGeminiDir,
            continuationKey: `agy:home:${normalizeFsKey(effectiveDir, this.platform)}`,
            dirLabel: managed ? "" : compactDirLabel(row.configDir, this.homedir, this.platform),
            managed,
        };
    }
    resolveById(id, engine) {
        if (!isCliAccountEngine(engine))
            return null;
        if (id) {
            const row = this.options.store.getAccount(id);
            if (row && row.engine === engine)
                return this.resolveRow(row);
            return null;
        }
        const rows = this.options.store.listAccounts().filter((r) => r.engine === engine);
        const chosen = rows.find((r) => r.isDefault) ?? rows[0];
        return chosen ? this.resolveRow(chosen) : null;
    }
    allResolved(engine) {
        if (!this.resolvedCache) {
            this.resolvedCache = this.options.store
                .listAccounts()
                .filter((r) => isCliAccountEngine(r.engine))
                .map((r) => this.resolveRow(r));
        }
        return engine ? this.resolvedCache.filter((a) => a.row.engine === engine) : this.resolvedCache;
    }
    accountVersion(id) {
        return this.accountVersions.get(id) ?? 0;
    }
    bumpAccountVersion(id) {
        const next = (this.accountVersions.get(id) ?? 0) + 1;
        this.accountVersions.set(id, next);
        return next;
    }
    invalidateCache(accountId) {
        this.resolvedCache = null;
        if (accountId)
            this.bumpAccountVersion(accountId);
    }
    withConfigLock(fn) {
        const prev = this.configLock;
        const next = prev.catch(() => undefined).then(fn);
        this.configLock = next;
        const noop = () => undefined;
        void next.then(noop, noop);
        return next;
    }
    /** Match a scanned session `configDir` back to an account id using cached resolved list. */
    matchByConfigDir(engine, configDir) {
        const res = this.matchByConfigDirStrict(engine, configDir);
        if (res.kind === "unique")
            return res.account.row.id;
        if (res.kind === "ambiguous")
            return (res.accounts.find((a) => a.row.isDefault) ?? res.accounts[0]).row.id;
        return undefined;
    }
    /** Strict match that merges effectiveDir and sharedHomePath candidates by account id
     * so a built-in default Codex home never shadows a custom shared-home account. */
    matchByConfigDirStrict(engine, configDir) {
        if (!isCliAccountEngine(engine) || !configDir)
            return { kind: "none" };
        const target = normalizeFsKey(configDir, this.platform);
        const list = this.allResolved(engine);
        const matched = new Map();
        for (const acc of list) {
            if (normalizeFsKey(acc.effectiveDir, this.platform) === target) {
                matched.set(acc.row.id, acc);
            }
            else if (engine === "codex" && acc.codexLayout && normalizeFsKey(acc.codexLayout.sharedHomePath, this.platform) === target) {
                matched.set(acc.row.id, acc);
            }
        }
        if (matched.size === 0)
            return { kind: "none" };
        if (matched.size === 1)
            return { kind: "unique", account: [...matched.values()][0] };
        return { kind: "ambiguous", accounts: [...matched.values()] };
    }
    /** Deduplicated roots for SessionDiscovery (never double-scans Codex shadow homes; preserves standard dirs). */
    discoveryRoots() {
        const dedup = (dirs) => {
            const seen = new Set();
            const out = [];
            for (const dir of dirs) {
                const key = normalizeFsKey(dir, this.platform);
                if (seen.has(key))
                    continue;
                seen.add(key);
                out.push(dir);
            }
            return out;
        };
        const claudeDirs = dedup([
            ...this.allResolved("claude").map((a) => a.effectiveDir),
            this.pathApi.join(this.homedir, ".claude"),
        ]);
        const codexHomes = dedup([
            ...this.allResolved("codex").map((a) => a.codexLayout?.sharedHomePath ?? a.effectiveDir),
            this.pathApi.join(this.homedir, ".codex"),
        ]);
        const agyDirs = dedup([
            ...this.allResolved("agy").map((a) => a.effectiveDir),
            this.pathApi.join(this.homedir, ".gemini", "antigravity-cli"),
        ]);
        return { claudeDirs, codexHomes, agyDirs };
    }
    /** Build an isolated environment for spawning/probing/authenticating under this account. */
    buildIsolatedEnv(resolved, baseEnv = this.env) {
        const env = { ...baseEnv };
        if (resolved.row.engine === "claude") {
            stripEnvVars(env, CLAUDE_STRIP_ENV_VARS, this.platform);
        }
        if (!resolved.row.builtIn) {
            stripEnvVars(env, HOST_AUTH_STRIP_ENV_VARS, this.platform);
        }
        assignEnvVars(env, this.processEnv(resolved, baseEnv), this.platform);
        return env;
    }
    /** Build environment overrides for spawning the CLI under this account. */
    processEnv(resolved, baseEnv = this.env) {
        const engine = resolved.row.engine;
        if (engine === "codex") {
            const defaultDir = defaultEngineDir("codex", this.homedir, baseEnv, this.platform);
            if (normalizeFsKey(resolved.effectiveDir, this.platform) === normalizeFsKey(defaultDir, this.platform)) {
                return {};
            }
            return { CODEX_HOME: resolved.effectiveDir };
        }
        if (engine === "claude") {
            const defaultDir = defaultEngineDir("claude", this.homedir, baseEnv, this.platform);
            if (normalizeFsKey(resolved.effectiveDir, this.platform) === normalizeFsKey(defaultDir, this.platform)) {
                return {};
            }
            return { CLAUDE_CONFIG_DIR: resolved.effectiveDir };
        }
        if (engine === "agy" && resolved.agyGeminiDir) {
            return agyIsolationEnv(resolved.agyGeminiDir, resolved.effectiveDir, baseEnv, this.platform);
        }
        return {};
    }
    /** Extra CLI argv required for launching this account (e.g. Codex shadow marketplace override). */
    extraLaunchArgs(resolved) {
        if (resolved.row.engine === "codex" && resolved.codexLayout) {
            return codexShadowLaunchArgs(resolved.codexLayout, this.platform);
        }
        if (resolved.row.engine === "agy" && resolved.agyGeminiDir) {
            return ["--gemini-dir", resolved.agyGeminiDir, "--app-data-dir", "antigravity-cli"];
        }
        return [];
    }
    collectReservedAgyDirs() {
        const candidates = [];
        const add = (raw) => {
            const trimmed = raw?.trim();
            if (trimmed)
                candidates.push(this.pathApi.resolve(trimmed));
        };
        const homes = new Set();
        const addHome = (raw) => {
            const trimmed = raw?.trim();
            if (trimmed)
                homes.add(this.pathApi.resolve(trimmed));
        };
        addHome(this.homedir);
        addHome(getEnvVar(this.env, "HOME", this.platform));
        addHome(getEnvVar(this.env, "USERPROFILE", this.platform));
        for (const home of homes) {
            add(this.pathApi.join(home, ".gemini"));
            add(this.pathApi.join(home, ".gemini", "antigravity-cli"));
            add(this.pathApi.join(home, ".gemini", "antigravity"));
        }
        add(defaultEngineDir("agy", this.homedir, this.env, this.platform, this.options.defaultAgyDir));
        add(defaultEngineDir("agy", this.homedir, this.env, this.platform));
        add(this.options.defaultAgyDir);
        for (const extra of this.options.reservedAgyDirs ?? [])
            add(extra);
        const seen = new Set();
        const out = [];
        for (const dir of candidates) {
            const key = normalizeFsKey(dir, this.platform);
            if (seen.has(key))
                continue;
            seen.add(key);
            out.push(dir);
        }
        return out;
    }
    async assertUniqueCanonicalDir(resolved, excludeId) {
        if (this.disposed)
            throw new AccountConfigError("conflict", "账号管理器已关闭");
        const targetId = await canonicalDirIdentity(resolved.effectiveDir, this.platform);
        const targetGeminiId = resolved.agyGeminiDir ? await canonicalDirIdentity(resolved.agyGeminiDir, this.platform) : null;
        const targetDirs = resolved.agyGeminiDir ? [resolved.effectiveDir, resolved.agyGeminiDir] : [resolved.effectiveDir];
        const targetFileIds = new Set();
        const isMissingErr = (err) => {
            const code = err?.code;
            return code === "ENOENT" || code === "ENOTDIR";
        };
        for (const dir of targetDirs) {
            for (const file of PRIVATE_CREDENTIAL_FILES) {
                const full = this.pathApi.join(dir, file);
                let st;
                try {
                    st = await lstat(full);
                }
                catch (err) {
                    if (isMissingErr(err))
                        continue;
                    throw new AccountConfigError("conflict", "无法校验账号凭据文件状态");
                }
                if (st.isSymbolicLink()) {
                    throw new AccountConfigError("conflict", "账号凭据文件不能是符号链接");
                }
                if (AGY_CREDENTIAL_FILE_SET.has(file) && st.nlink > 1) {
                    throw new AccountConfigError("conflict", "账号凭据文件不能是硬链接");
                }
                if (st.ino > 0)
                    targetFileIds.add(`${st.dev}:${st.ino}`);
            }
        }
        if (resolved.row.engine === "agy" && !resolved.row.builtIn) {
            for (const reserved of this.collectReservedAgyDirs()) {
                const reservedId = await canonicalDirIdentity(reserved, this.platform);
                if (identitiesMatch(reservedId, targetId) || (targetGeminiId && identitiesMatch(reservedId, targetGeminiId))) {
                    throw new AccountConfigError("conflict", "不能使用系统默认 Antigravity 目录");
                }
            }
        }
        if (this.disposed)
            throw new AccountConfigError("conflict", "账号管理器已关闭");
        const allPeers = this.options.store.listAccounts().filter((r) => r.id !== excludeId && isCliAccountEngine(r.engine));
        for (const peer of allPeers) {
            const peerResolved = this.resolveRow(peer);
            const peerId = await canonicalDirIdentity(peerResolved.effectiveDir, this.platform);
            if (identitiesMatch(peerId, targetId)) {
                throw new AccountConfigError("conflict", `该目录已被「${peer.name}」使用`);
            }
            if (targetGeminiId && peerResolved.agyGeminiDir) {
                const gB = await canonicalDirIdentity(peerResolved.agyGeminiDir, this.platform);
                if (identitiesMatch(targetGeminiId, gB)) {
                    throw new AccountConfigError("conflict", `该目录已被「${peer.name}」使用`);
                }
            }
            if (targetFileIds.size > 0) {
                const peerDirs = peerResolved.agyGeminiDir ? [peerResolved.effectiveDir, peerResolved.agyGeminiDir] : [peerResolved.effectiveDir];
                for (const dir of peerDirs) {
                    for (const file of PRIVATE_CREDENTIAL_FILES) {
                        let st;
                        try {
                            st = await stat(this.pathApi.join(dir, file));
                        }
                        catch (err) {
                            if (isMissingErr(err))
                                continue;
                            throw new AccountConfigError("conflict", "无法校验其他账号凭据文件状态");
                        }
                        if (st.ino > 0 && targetFileIds.has(`${st.dev}:${st.ino}`)) {
                            throw new AccountConfigError("conflict", `账号凭据文件与「${peer.name}」冲突`);
                        }
                    }
                }
            }
        }
    }
    /** Read-only validation of a non-built-in account's directory safety and uniqueness (never creates dirs). */
    async assertAccountDirValid(resolved) {
        if (this.disposed)
            throw new AccountConfigError("conflict", "账号管理器已关闭");
        if (resolved.row.builtIn)
            return;
        assertSafeLocalDir(resolved.effectiveDir, this.homedir, this.platform);
        if (resolved.agyGeminiDir)
            assertSafeLocalDir(resolved.agyGeminiDir, this.homedir, this.platform);
        if (resolved.codexLayout)
            assertSafeLocalDir(resolved.codexLayout.sharedHomePath, this.homedir, this.platform);
        await this.assertUniqueCanonicalDir(resolved, resolved.row.id);
    }
    /** Validates that `dir` uniquely resolves to a non-built-in Antigravity account and passes directory checks. */
    async assertIsolatedAgyDirValid(dir) {
        if (this.disposed)
            throw new AccountConfigError("conflict", "账号管理器已关闭");
        const matched = this.matchByConfigDirStrict("agy", dir);
        if (matched.kind !== "unique" || matched.account.row.builtIn) {
            throw new AccountConfigError("conflict", "账号目录无效或已变更");
        }
        await this.assertAccountDirValid(matched.account);
    }
    async inspectIsolatedAgyDir(resolved) {
        if (this.disposed)
            return { kind: "conflict", message: "账号管理器已关闭" };
        if (resolved.row.builtIn || resolved.row.engine !== "agy" || !resolved.agyGeminiDir) {
            return { kind: "conflict", message: "账号目录无效或已变更" };
        }
        try {
            await this.assertAccountDirValid(resolved);
        }
        catch (err) {
            return { kind: "conflict", message: err instanceof Error ? err.message : "账号目录无效或发生冲突" };
        }
        let geminiLst;
        try {
            geminiLst = await lstat(resolved.agyGeminiDir);
        }
        catch (err) {
            if (err?.code === "ENOENT") {
                return resolved.managed ? { kind: "no_app_dir" } : { kind: "missing" };
            }
            return { kind: "conflict", message: "账号目录无效或已变更" };
        }
        if (geminiLst.isSymbolicLink() || !geminiLst.isDirectory()) {
            return { kind: "conflict", message: "账号目录无效或已变更" };
        }
        let effectiveLst;
        try {
            effectiveLst = await lstat(resolved.effectiveDir);
        }
        catch (err) {
            if (err?.code === "ENOENT") {
                return { kind: "no_app_dir" };
            }
            return { kind: "conflict", message: "账号目录无效或已变更" };
        }
        if (effectiveLst.isSymbolicLink() || !effectiveLst.isDirectory()) {
            return { kind: "conflict", message: "账号目录无效或已变更" };
        }
        let geminiReal;
        let effectiveReal;
        let geminiSt;
        let effectiveSt;
        try {
            geminiReal = await realpath(resolved.agyGeminiDir);
            effectiveReal = await realpath(resolved.effectiveDir);
            geminiSt = await stat(geminiReal);
            effectiveSt = await stat(effectiveReal);
        }
        catch {
            return { kind: "conflict", message: "账号目录不存在或已变更" };
        }
        if (!geminiSt.isDirectory() || !effectiveSt.isDirectory()) {
            return { kind: "conflict", message: "账号目录无效或已变更" };
        }
        const parentOfEffective = this.pathApi.dirname(effectiveReal);
        const baseOfEffective = this.pathApi.basename(effectiveReal);
        const expectedBase = this.pathApi.basename(resolved.effectiveDir);
        if (normalizeFsKey(parentOfEffective, this.platform) !== normalizeFsKey(geminiReal, this.platform)
            || normalizeFsKey(baseOfEffective, this.platform) !== normalizeFsKey(expectedBase, this.platform)) {
            return { kind: "conflict", message: "账号目录无效或已变更" };
        }
        const gemId = {
            key: normalizeFsKey(geminiReal, this.platform),
            ...(geminiSt.ino > 0 ? { fsId: `${geminiSt.dev}:${geminiSt.ino}` } : {}),
        };
        const effId = {
            key: normalizeFsKey(effectiveReal, this.platform),
            ...(effectiveSt.ino > 0 ? { fsId: `${effectiveSt.dev}:${effectiveSt.ino}` } : {}),
        };
        for (const reserved of this.collectReservedAgyDirs()) {
            const reservedId = await canonicalDirIdentity(reserved, this.platform);
            if (identitiesMatch(reservedId, gemId) || identitiesMatch(reservedId, effId)) {
                return { kind: "conflict", message: "不能使用系统默认 Antigravity 目录" };
            }
        }
        return {
            kind: "ok",
            identity: {
                geminiReal,
                effectiveReal,
                ...(gemId.fsId ? { geminiFsId: gemId.fsId } : {}),
                ...(effId.fsId ? { effectiveFsId: effId.fsId } : {}),
            },
        };
    }
    /** Validates an existing non-built-in Antigravity account directory via `lstat` + `realpath` + `stat`,
     * binding parent (`agyGeminiDir`) and child (`effectiveDir`) against symlink/parent-swap TOCTOU. */
    async verifyAccountDirIdentity(resolved) {
        const inspected = await this.inspectIsolatedAgyDir(resolved);
        if (inspected.kind === "ok")
            return inspected.identity;
        if (inspected.kind === "conflict")
            throw new AccountConfigError("conflict", inspected.message);
        throw new AccountConfigError("conflict", "账号目录不存在或已变更");
    }
    /** Resolves `dir` strictly to a unique non-built-in Antigravity account and returns its verified identity. */
    async verifyIsolatedAgyDirIdentity(dir) {
        if (this.disposed)
            throw new AccountConfigError("conflict", "账号管理器已关闭");
        const matched = this.matchByConfigDirStrict("agy", dir);
        if (matched.kind !== "unique" || matched.account.row.builtIn) {
            throw new AccountConfigError("conflict", "账号目录无效或已变更");
        }
        return this.verifyAccountDirIdentity(matched.account);
    }
    /** Prepare directory/shadow home on disk before launching or logging in. */
    async prepareForUse(resolved) {
        await this.assertAccountDirValid(resolved);
        if (resolved.row.engine === "codex" && resolved.codexLayout) {
            await materializeCodexShadowHome(resolved.codexLayout, this.platform);
            await mkdir(resolved.effectiveDir, { recursive: true });
            return;
        }
        if (resolved.row.engine === "agy" && resolved.agyGeminiDir) {
            await mkdir(resolved.agyGeminiDir, { recursive: true });
        }
        await mkdir(resolved.effectiveDir, { recursive: true });
    }
    listViews() {
        return this.allResolved().map((resolved) => this.toView(resolved));
    }
    toView(resolved) {
        const rt = this.runtime.get(resolved.row.id);
        return {
            id: resolved.row.id,
            engine: resolved.row.engine,
            name: resolved.row.name,
            builtIn: resolved.row.builtIn,
            isDefault: resolved.row.isDefault,
            sharedHome: resolved.row.sharedHome,
            continuationKey: resolved.continuationKey,
            dirLabel: resolved.dirLabel,
            status: rt?.status ?? "unknown",
            ...(rt?.statusDetail ? { statusDetail: rt.statusDetail } : {}),
            ...(rt?.weekly && rt.weekly.length > 0 ? { weekly: rt.weekly } : {}),
        };
    }
    emit() {
        if (this.disposed)
            return;
        this.options.onChanged?.(this.listViews());
    }
    async upsert(input, opts) {
        return this.withConfigLock(async () => {
            const name = input.name.trim();
            if (!name)
                throw new AccountConfigError("invalid", "请输入名称");
            const existing = input.id ? this.options.store.getAccount(input.id) : null;
            if (input.id && !existing)
                throw new AccountConfigError("not_found", "账号不存在");
            if (existing && existing.engine !== input.engine)
                throw new AccountConfigError("invalid", "不能更改运行工具");
            const allRows = this.options.store.listAccounts();
            if (!existing && allRows.length >= CLI_ACCOUNT_LIMITS.perDevice) {
                throw new AccountConfigError("conflict", `单台设备最多配置 ${CLI_ACCOUNT_LIMITS.perDevice} 个账号`);
            }
            const peers = allRows.filter((r) => r.engine === input.engine && r.id !== existing?.id);
            if (peers.some((r) => r.name.toLowerCase() === name.toLowerCase())) {
                throw new AccountConfigError("conflict", "已有同名账号");
            }
            const nextSharedHome = existing?.builtIn
                ? existing.sharedHome
                : input.engine === "codex"
                    ? (input.sharedHome !== undefined ? input.sharedHome : (existing ? existing.sharedHome : true))
                    : false;
            const nextMainDir = existing?.builtIn
                ? existing.mainDir
                : input.engine === "codex"
                    ? (input.mainDir !== undefined ? input.mainDir.trim() : (existing?.mainDir ?? ""))
                    : "";
            const nextConfigDir = existing?.builtIn
                ? existing.configDir
                : (input.configDir !== undefined ? input.configDir.trim() : (existing?.configDir ?? ""));
            // Validate any user-supplied local paths before touching the filesystem.
            if (!existing?.builtIn) {
                if (nextConfigDir)
                    assertSafeLocalDir(nextConfigDir, this.homedir, this.platform);
                if (nextMainDir)
                    assertSafeLocalDir(nextMainDir, this.homedir, this.platform);
            }
            const id = existing?.id ?? `acc_${randomBytes(6).toString("hex")}`;
            const candidate = {
                id,
                engine: input.engine,
                name,
                builtIn: existing?.builtIn ?? false,
                isDefault: existing?.isDefault ?? false,
                sharedHome: nextSharedHome,
                mainDir: nextMainDir,
                configDir: nextConfigDir,
                createdAt: existing?.createdAt ?? Date.now(),
                updatedAt: Date.now(),
            };
            let resolved;
            try {
                resolved = this.resolveRow(candidate);
            }
            catch (error) {
                if (error instanceof CodexShadowHomeError)
                    throw new AccountConfigError("conflict", error.message);
                throw error;
            }
            const identityChanged = Boolean(existing
                && (existing.configDir !== candidate.configDir
                    || existing.mainDir !== candidate.mainDir
                    || existing.sharedHome !== candidate.sharedHome));
            if (!candidate.builtIn) {
                await this.assertUniqueCanonicalDir(resolved, existing?.id);
                if (candidate.configDir) {
                    let info = null;
                    try {
                        info = await stat(resolved.agyGeminiDir ?? resolved.effectiveDir);
                    }
                    catch (err) {
                        if (!isFsMissingError(err))
                            throw new AccountConfigError("conflict", "无法校验账号目录状态");
                    }
                    if (info && !info.isDirectory()) {
                        throw new AccountConfigError("invalid", "所选路径不是文件夹");
                    }
                }
            }
            // Run identity-change guard (active session check & auth cancellation) BEFORE mutating any files on disk.
            if (identityChanged && opts?.onIdentityChange) {
                await opts.onIdentityChange(candidate.id);
            }
            if (!candidate.builtIn) {
                try {
                    await this.prepareForUse(resolved);
                }
                catch (error) {
                    if (error instanceof CodexShadowHomeError || error instanceof AccountConfigError) {
                        throw new AccountConfigError("conflict", error.message);
                    }
                    throw new AccountConfigError("invalid", "无法准备账号目录");
                }
            }
            if (identityChanged) {
                opts?.assertIdleBeforeCommit?.(candidate.id);
            }
            const saved = this.options.store.upsertAccount({
                id: candidate.id,
                engine: candidate.engine,
                name: candidate.name,
                builtIn: candidate.builtIn,
                sharedHome: candidate.sharedHome,
                mainDir: candidate.mainDir,
                configDir: candidate.configDir,
            });
            if (identityChanged)
                this.runtime.delete(saved.id);
            this.invalidateCache(saved.id);
            const view = await this.probeOne(this.resolveRow(saved), false, true, opts?.deadlineAt);
            this.emit();
            return view;
        });
    }
    async remove(id, opts) {
        return this.withConfigLock(async () => {
            const existing = this.options.store.getAccount(id);
            if (!existing || existing.builtIn) {
                throw new AccountConfigError("not_found", "无法移除默认或不存在的账号");
            }
            await opts?.onBeforeRemove?.(id);
            opts?.assertIdleBeforeCommit?.(id);
            const removed = this.options.store.removeAccount(id);
            if (!removed)
                throw new AccountConfigError("not_found", "无法移除默认或不存在的账号");
            this.runtime.delete(id);
            this.invalidateCache(id);
            this.emit();
            return true;
        });
    }
    async setDefault(id) {
        return this.withConfigLock(async () => {
            const row = this.options.store.getAccount(id);
            if (!row)
                throw new AccountConfigError("not_found", "账号不存在");
            this.options.store.setDefaultAccount(id);
            this.invalidateCache(id);
            this.emit();
            return true;
        });
    }
    markStatus(id, status, statusDetail, opts) {
        if (this.disposed)
            return;
        this.bumpAccountVersion(id);
        const prev = this.runtime.get(id);
        const at = Date.now();
        const next = opts?.resetQuota ? { status } : { ...prev, status };
        if (statusDetail) {
            next.statusDetail = statusDetail;
        }
        else if (opts?.resetQuota || status === "ok") {
            delete next.statusDetail;
        }
        if (status === "ok") {
            next.probedAt = at;
            next.lastVerifiedOkAt = at;
        }
        else {
            const preserved = status === "unknown" ? prev?.lastVerifiedOkAt : undefined;
            if (preserved !== undefined)
                next.lastVerifiedOkAt = preserved;
            else
                delete next.lastVerifiedOkAt;
        }
        this.runtime.set(id, next);
        this.emit();
    }
    updateWeekly(id, weekly) {
        const prev = this.runtime.get(id);
        this.runtime.set(id, { status: prev?.status ?? "unknown", ...(prev?.statusDetail ? { statusDetail: prev.statusDetail } : {}), ...(weekly ? { weekly } : {}) });
    }
    async probeAll(opts = {}) {
        if (this.disposed)
            return [];
        const targetIds = opts.id
            ? [opts.id]
            : this.allResolved().map((r) => r.row.id);
        let idx = 0;
        const worker = async () => {
            while (idx < targetIds.length) {
                if (this.disposed)
                    return;
                if (opts.deadlineAt !== undefined && remainingTimeoutMs(opts.deadlineAt, 1_000) === null)
                    return;
                const targetId = targetIds[idx++];
                const row = this.options.store.getAccount(targetId);
                if (!row || !isCliAccountEngine(row.engine))
                    continue;
                // Resolve directory and capture per-account version together at execution time.
                const resolved = this.resolveRow(row);
                await this.probeOne(resolved, opts.includeQuota === true, opts.force === true, opts.deadlineAt);
            }
        };
        const count = Math.min(PROBE_CONCURRENCY, targetIds.length);
        await Promise.all(Array.from({ length: count }, () => worker()));
        if (this.disposed)
            return [];
        const views = this.listViews();
        if (opts.emit !== false)
            this.options.onChanged?.(views);
        return views;
    }
    async probeOne(resolved, includeQuota, force = false, deadlineAt) {
        if (this.disposed)
            return this.toView(resolved);
        const id = resolved.row.id;
        const version = this.accountVersion(id);
        const existing = this.inFlightProbes.get(id);
        if (!force && existing && existing.version === version && (!includeQuota || existing.includeQuota)) {
            return existing.promise;
        }
        const prev = this.runtime.get(id);
        if (!force && prev?.probedAt && Date.now() - prev.probedAt < PROBE_CACHE_MS && (!includeQuota || prev.weekly !== undefined || prev.status !== "ok")) {
            if (resolved.row.engine === "agy" && !resolved.row.builtIn) {
                const seqAtStart = this.probeSeq.get(id) ?? 0;
                const isCurrentCache = () => !this.disposed
                    && this.accountVersion(id) === version
                    && (this.probeSeq.get(id) ?? 0) === seqAtStart
                    && this.runtime.get(id) === prev;
                const inspected = await this.inspectIsolatedAgyDir(resolved);
                if (!isCurrentCache())
                    return this.toView(resolved);
                if (inspected.kind === "missing") {
                    this.runtime.set(id, { status: "missing", statusDetail: "目录不存在", probedAt: Date.now() });
                    return this.toView(resolved);
                }
                if (inspected.kind === "conflict") {
                    this.runtime.set(id, { status: "conflict", statusDetail: inspected.message, probedAt: Date.now() });
                    return this.toView(resolved);
                }
                if (inspected.kind === "no_app_dir") {
                    if (prev.status === "ok" || prev.status === "conflict" || prev.status === "missing") {
                        this.runtime.set(id, { status: "unauth", probedAt: Date.now() });
                    }
                    return this.toView(resolved);
                }
                if (prev.status === "conflict" || prev.status === "missing") {
                    // Directory recovered from conflict/missing: drop stale cache and re-probe.
                    this.runtime.set(id, { status: "unknown" });
                    const concurrent = this.inFlightProbes.get(id);
                    if (concurrent && concurrent.version === version && (!includeQuota || concurrent.includeQuota)) {
                        return concurrent.promise;
                    }
                }
                else {
                    const current = await readAgyTokenFile(inspected.identity.effectiveReal, this.env, this.platform);
                    if (!isCurrentCache())
                        return this.toView(resolved);
                    const currentKey = current ? `${current.fileName}:${current.fingerprint}` : undefined;
                    if (!current) {
                        if (prev.status === "ok") {
                            this.runtime.set(id, { status: "unauth", probedAt: Date.now() });
                        }
                        return this.toView(resolved);
                    }
                    if (prev.status === "ok" && prev.tokenKey === currentKey) {
                        return this.toView(resolved);
                    }
                    // Token appeared or rotated: drop stale weekly/probedAt and re-probe.
                    this.runtime.set(id, {
                        status: prev.status,
                        ...(prev.statusDetail ? { statusDetail: prev.statusDetail } : {}),
                    });
                    const concurrent = this.inFlightProbes.get(id);
                    if (concurrent && concurrent.version === version && (!includeQuota || concurrent.includeQuota)) {
                        return concurrent.promise;
                    }
                }
            }
            else {
                return this.toView(resolved);
            }
        }
        const seq = (this.probeSeq.get(id) ?? 0) + 1;
        this.probeSeq.set(id, seq);
        const promise = this.runProbeOne(resolved, includeQuota, version, seq, deadlineAt);
        const entry = { version, includeQuota, promise };
        this.inFlightProbes.set(id, entry);
        const cleanup = () => {
            if (this.inFlightProbes.get(id) === entry)
                this.inFlightProbes.delete(id);
        };
        void promise.then(cleanup, cleanup);
        return promise;
    }
    async runProbeOne(resolved, includeQuota, version, seq, deadlineAt) {
        const id = resolved.row.id;
        const isStale = () => this.disposed || version !== this.accountVersion(id) || seq !== this.probeSeq.get(id) || !this.options.store.getAccount(id);
        const commitRuntime = (next) => {
            if (!isStale())
                this.runtime.set(id, next);
            return this.toView(resolved);
        };
        const prev = this.runtime.get(id);
        const engine = resolved.row.engine;
        const checkDir = resolved.agyGeminiDir ?? resolved.effectiveDir;
        const probedAt = Date.now();
        if (!resolved.row.builtIn && !resolved.managed && engine !== "agy" && !existsSync(checkDir)) {
            return commitRuntime({ status: "missing", statusDetail: "目录不存在", probedAt });
        }
        // Resolve CLI executable BEFORE final directory/credential identity checks to minimize TOCTOU window.
        const executable = await this.options.findCli(engine);
        if (isStale())
            return this.toView(resolved);
        let initialAgyIdentity;
        if (!resolved.row.builtIn) {
            if (engine === "agy") {
                const inspected = await this.inspectIsolatedAgyDir(resolved);
                if (isStale())
                    return this.toView(resolved);
                if (inspected.kind === "missing") {
                    return commitRuntime({ status: "missing", statusDetail: "目录不存在", probedAt });
                }
                if (inspected.kind === "conflict") {
                    return commitRuntime({ status: "conflict", statusDetail: inspected.message, probedAt });
                }
                if (inspected.kind === "no_app_dir") {
                    return commitRuntime({ status: "unauth", probedAt });
                }
                initialAgyIdentity = inspected.identity;
            }
            else {
                try {
                    await this.assertUniqueCanonicalDir(resolved, id);
                }
                catch (error) {
                    const msg = error instanceof Error ? error.message : "目录冲突";
                    return commitRuntime({ status: "conflict", statusDetail: msg, probedAt });
                }
                if (isStale())
                    return this.toView(resolved);
            }
        }
        if (engine === "codex" && resolved.codexLayout?.mode === "authOverlay") {
            try {
                await materializeCodexShadowHome(resolved.codexLayout, this.platform);
            }
            catch (error) {
                const msg = error instanceof Error ? error.message : "目录冲突";
                return commitRuntime({ status: "conflict", statusDetail: msg, probedAt });
            }
        }
        let status = "unknown";
        let statusDetail;
        let verifiedOk = false;
        let weekly;
        let tokenKey;
        let clearWeekly = false;
        let skipCache = false;
        let quotaHandled = false;
        if (engine === "codex") {
            status = await this.checkCodexAuth(resolved, executable, deadlineAt);
            verifiedOk = status === "ok";
        }
        else if (engine === "claude") {
            status = await this.checkClaudeAuth(resolved, executable, deadlineAt);
            verifiedOk = status === "ok";
        }
        else {
            const agyRes = await this.checkAgyAuth(resolved, executable, includeQuota, prev, isStale, deadlineAt, initialAgyIdentity);
            if (isStale())
                return this.toView(resolved);
            status = agyRes.status;
            statusDetail = agyRes.statusDetail;
            verifiedOk = agyRes.verified;
            weekly = agyRes.weekly;
            tokenKey = agyRes.tokenKey;
            clearWeekly = agyRes.clearWeekly === true;
            skipCache = agyRes.skipCache === true;
            quotaHandled = agyRes.quotaHandled;
        }
        if (status !== "ok" || clearWeekly) {
            weekly = undefined;
        }
        else if (weekly === undefined) {
            weekly = prev?.weekly;
        }
        if (status === "ok" && includeQuota && !quotaHandled && this.options.probeQuota && !isStale()) {
            try {
                const fresh = await this.options.probeQuota(resolved, executable, deadlineAt);
                if (fresh !== undefined)
                    weekly = fresh;
            }
            catch {
                // Keep previous cached weekly snapshot on transient probe failure.
            }
        }
        return commitRuntime({
            status,
            ...(statusDetail ? { statusDetail } : {}),
            ...(!skipCache ? { probedAt } : {}),
            ...(verifiedOk ? { lastVerifiedOkAt: probedAt } : status === "ok" && prev?.lastVerifiedOkAt ? { lastVerifiedOkAt: prev.lastVerifiedOkAt } : {}),
            ...(weekly !== undefined ? { weekly } : {}),
            ...(tokenKey ? { tokenKey } : {}),
        });
    }
    async checkCodexAuth(resolved, executable, deadlineAt) {
        const authFile = this.pathApi.join(resolved.effectiveDir, "auth.json");
        try {
            const text = await readFile(authFile, "utf8");
            const data = JSON.parse(text);
            if (data && typeof data === "object" && (data.OPENAI_API_KEY || data.tokens || data.access_token)) {
                return "ok";
            }
        }
        catch {
            // Fall through to CLI check (supports OS keyring credential storage).
        }
        if (!executable)
            return resolved.row.builtIn ? "unknown" : "unauth";
        const timeout = remainingTimeoutMs(deadlineAt, 10_000);
        if (timeout === null)
            return resolved.row.builtIn ? "unknown" : "unauth";
        const env = this.buildIsolatedEnv(resolved);
        return new Promise((resolve) => {
            execCli(executable, ["login", "status"], { env, timeout }, (err, stdout, stderr) => {
                if (!err) {
                    resolve("ok");
                    return;
                }
                const text = `${stdout ?? ""}\n${stderr ?? ""}`.toLowerCase();
                if (text.includes("not logged in") || text.includes("logged out") || text.includes("no credentials") || text.includes("unauthenticated")) {
                    resolve("unauth");
                }
                else {
                    resolve(resolved.row.builtIn ? "unknown" : "unauth");
                }
            });
        });
    }
    async checkClaudeAuth(resolved, executable, deadlineAt) {
        if (!executable)
            return resolved.row.builtIn ? "unknown" : "unauth";
        const credFallback = () => {
            const cred = this.pathApi.join(resolved.effectiveDir, ".credentials.json");
            return existsSync(cred) ? "ok" : (resolved.row.builtIn ? "unknown" : "unauth");
        };
        const timeout = remainingTimeoutMs(deadlineAt, 12_000);
        if (timeout === null)
            return credFallback();
        const env = this.buildIsolatedEnv(resolved);
        try {
            const stdout = await new Promise((resolve, reject) => {
                execCli(executable, ["auth", "status", "--json"], { env, timeout }, (err, out) => {
                    if (err)
                        reject(err);
                    else
                        resolve(out);
                });
            });
            const parsed = JSON.parse(stdout);
            return parsed.loggedIn === true ? "ok" : "unauth";
        }
        catch {
            return credFallback();
        }
    }
    async resolveProxyEnv() {
        try {
            return await (this.options.systemProxy ?? systemProxyEnvironment)(this.platform, this.env);
        }
        catch {
            return {};
        }
    }
    async checkAgyAuth(resolved, executable, includeQuota, prev, isStale, deadlineAt, initialIdentity) {
        const runProbe = this.options.probeAgyUsage ?? probeAgyUsage;
        if (!resolved.row.builtIn) {
            const verifyDir = () => this.verifyAccountDirIdentity(resolved);
            let verifiedId;
            if (initialIdentity) {
                verifiedId = initialIdentity;
            }
            else {
                const inspected = await this.inspectIsolatedAgyDir(resolved);
                if (isStale())
                    return { status: "unknown", verified: false, quotaHandled: true };
                if (inspected.kind === "missing") {
                    return { status: "missing", verified: false, statusDetail: "目录不存在", clearWeekly: true, quotaHandled: true };
                }
                if (inspected.kind === "conflict") {
                    return {
                        status: "conflict",
                        verified: false,
                        statusDetail: inspected.message,
                        clearWeekly: true,
                        quotaHandled: true,
                    };
                }
                if (inspected.kind === "no_app_dir") {
                    return { status: "unauth", verified: false, clearWeekly: true, quotaHandled: true };
                }
                verifiedId = inspected.identity;
            }
            const token = await readAgyTokenFile(verifiedId.effectiveReal, this.env, this.platform);
            if (!token)
                return { status: "unauth", verified: false, clearWeekly: true, quotaHandled: true };
            const tokenKey = `${token.fileName}:${token.fingerprint}`;
            const sameIdentity = prev?.tokenKey === tokenKey;
            if (!includeQuota || !executable || isStale()) {
                return { status: "ok", verified: true, tokenKey, clearWeekly: !sameIdentity, quotaHandled: true };
            }
            if (remainingTimeoutMs(deadlineAt, AGY_USAGE_TIMEOUT_MS) === null) {
                return { status: "ok", verified: false, tokenKey, clearWeekly: !sameIdentity, quotaHandled: true };
            }
            const proxyEnv = await this.resolveProxyEnv();
            if (isStale())
                return { status: "ok", verified: true, tokenKey, clearWeekly: !sameIdentity, quotaHandled: true };
            if (remainingTimeoutMs(deadlineAt, AGY_USAGE_TIMEOUT_MS) === null) {
                return { status: "ok", verified: false, tokenKey, clearWeekly: !sameIdentity, quotaHandled: true };
            }
            const res = await runProbe({
                executable,
                appDataDir: resolved.effectiveDir,
                builtIn: false,
                baseEnv: this.env,
                platform: this.platform,
                proxyEnv,
                verifyDir,
                initialIdentity: verifiedId,
                deadlineAt,
            }).catch(() => ({ kind: "failed" }));
            if (res.kind === "conflict") {
                return {
                    status: "conflict",
                    verified: false,
                    statusDetail: "账号目录无效或发生冲突",
                    clearWeekly: true,
                    quotaHandled: true,
                };
            }
            let currentKey;
            if (res.kind !== "no_token"
                && res.kind !== "changed"
                && res.postVerified === true
                && res.tokenKey !== undefined) {
                // `withAgyIsolatedHome` already ran post-subprocess `verifyDir` + `sameAgyDirIdentity`
                // + `readAgyTokenFile` and proved the directory and token still match `res.tokenKey`.
                currentKey = res.tokenKey;
            }
            else {
                let afterDir = verifiedId.effectiveReal;
                try {
                    const afterId = await verifyDir();
                    if (!sameAgyDirIdentity(verifiedId, afterId)) {
                        return {
                            status: "conflict",
                            verified: false,
                            statusDetail: "账号目录无效或发生冲突",
                            clearWeekly: true,
                            quotaHandled: true,
                        };
                    }
                    afterDir = afterId.effectiveReal;
                }
                catch {
                    return {
                        status: "conflict",
                        verified: false,
                        statusDetail: "账号目录无效或发生冲突",
                        clearWeekly: true,
                        quotaHandled: true,
                    };
                }
                const current = await readAgyTokenFile(afterDir, this.env, this.platform);
                if (!current) {
                    return {
                        status: "unauth",
                        verified: false,
                        clearWeekly: true,
                        ...(res.kind === "changed" ? { skipCache: true } : {}),
                        quotaHandled: true,
                    };
                }
                currentKey = `${current.fileName}:${current.fingerprint}`;
            }
            const usedKey = res.kind === "no_token" ? undefined : (res.tokenKey ?? tokenKey);
            if (res.kind === "changed" || (usedKey !== undefined && currentKey !== usedKey)) {
                return {
                    status: "ok",
                    verified: false,
                    tokenKey: currentKey,
                    clearWeekly: true,
                    skipCache: true,
                    quotaHandled: true,
                };
            }
            if (res.kind === "ok") {
                return { status: "ok", verified: true, weekly: res.weekly, tokenKey: usedKey ?? currentKey, quotaHandled: true };
            }
            if (res.kind === "no_token" || res.kind === "unauth") {
                return { status: "unauth", verified: false, clearWeekly: true, quotaHandled: true };
            }
            return {
                status: "ok",
                verified: false,
                tokenKey: usedKey ?? currentKey,
                clearWeekly: (usedKey ?? currentKey) !== prev?.tokenKey,
                quotaHandled: true,
            };
        }
        const recentOk = prev?.lastVerifiedOkAt !== undefined && Date.now() - prev.lastVerifiedOkAt < 10 * 60_000;
        const hasLocalToken = (await readAgyTokenFile(resolved.effectiveDir, this.env, this.platform)) !== null;
        const fallbackStatus = hasLocalToken || recentOk ? "ok" : "unknown";
        if (!executable || (!includeQuota && hasLocalToken) || isStale()) {
            return { status: fallbackStatus, verified: hasLocalToken, quotaHandled: true };
        }
        if (remainingTimeoutMs(deadlineAt, AGY_USAGE_TIMEOUT_MS) === null) {
            return { status: fallbackStatus, verified: hasLocalToken, quotaHandled: true };
        }
        const proxyEnv = await this.resolveProxyEnv();
        if (isStale())
            return { status: fallbackStatus, verified: hasLocalToken, quotaHandled: true };
        if (remainingTimeoutMs(deadlineAt, AGY_USAGE_TIMEOUT_MS) === null) {
            return { status: fallbackStatus, verified: hasLocalToken, quotaHandled: true };
        }
        const res = await runProbe({
            executable,
            appDataDir: resolved.effectiveDir,
            builtIn: true,
            baseEnv: this.env,
            platform: this.platform,
            proxyEnv,
            deadlineAt,
        }).catch(() => ({ kind: "failed" }));
        if (res.kind === "ok")
            return { status: "ok", verified: true, weekly: res.weekly, quotaHandled: true };
        if (res.kind === "unauth")
            return { status: "unauth", verified: false, clearWeekly: true, quotaHandled: true };
        return { status: fallbackStatus, verified: hasLocalToken, quotaHandled: true };
    }
}
