import { chmod, mkdtemp } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { killCliTree, spawnCli } from "../../procs.ts";
import { assignEnvVars } from "./accounts.ts";
import { readAgyTokenFile, removeDirBestEffort, sameAgyDirIdentity } from "./agy-profile.ts";
import { normalizeFsKey } from "./codex-shadow-home.ts";
import { systemProxyEnvironment } from "./system-proxy.ts";
const FLOW_TIMEOUT_MS = 5 * 60_000;
const URL_READY_TIMEOUT_MS = 25_000;
const CODEX_URL_RE = /^https:\/\/(?:auth\.openai\.com|chatgpt\.com)\/[^\s]+$/i;
const CLAUDE_URL_RE = /https:\/\/(?:[a-z0-9-]+\.)?(?:claude\.ai|claude\.com|anthropic\.com)\/[^\s"'<>)]+/i;
const GOOGLE_URL_RE = /https:\/\/(?:accounts\.google\.com|antigravity\.google)\/[^\s"'<>)]+/i;
const NETWORK_ERROR_RE = /network error|i\/o timeout|dial tcp|econnrefused|econnreset|etimedout|enotfound|proxyconnect|tls handshake|failed to fetch|could not resolve|connectex/i;
// oxlint-disable-next-line eslint/no-control-regex
const ANSI_RE = /\u001b\[[0-9;]*[A-Za-z]/g;
const TERMINAL_PHASES = new Set(["succeeded", "failed", "cancelled"]);
function isSafeHttpsUrl(raw) {
    try {
        const parsed = new URL(raw);
        return parsed.protocol === "https:" && !parsed.username && !parsed.password;
    }
    catch {
        return false;
    }
}
function extractAuthCode(raw) {
    const trimmed = raw.trim();
    if (!trimmed || /[\r\n\0]/.test(trimmed))
        return null;
    if (/^https?:\/\//i.test(trimmed)) {
        try {
            const parsed = new URL(trimmed);
            const code = parsed.searchParams.get("code")?.trim();
            return code && !/[\r\n\0]/.test(code) ? code : null;
        }
        catch {
            return null;
        }
    }
    return trimmed;
}
export class CliAccountAuth {
    options;
    flows = new Map();
    byAccount = new Map();
    flowGen = new Map();
    backgroundProbes = new Set();
    terminatingDirs = new Map();
    stuckChildren = new Map();
    env;
    nextGen = 1;
    disposed = false;
    constructor(options) {
        this.options = options;
        this.env = options.env ?? process.env;
    }
    agyDirKeys(active) {
        if (active.resolved.row.engine !== "agy")
            return [];
        const plat = this.options.platform ?? process.platform;
        const keys = new Set([normalizeFsKey(active.resolved.effectiveDir, plat)]);
        if (active.verifiedDirIdentity) {
            keys.add(normalizeFsKey(active.verifiedDirIdentity.effectiveReal, plat));
        }
        return [...keys];
    }
    /** True while an Antigravity login child for `dir` is still being terminated or failed to exit. */
    hasTerminatingForDir(dir, platform) {
        const plat = platform ?? this.options.platform ?? process.platform;
        const target = normalizeFsKey(dir, plat);
        if ((this.terminatingDirs.get(target) ?? 0) > 0)
            return true;
        const stuck = this.stuckChildren.get(target);
        return Boolean(stuck && stuck.size > 0);
    }
    /** True while a login flow (including async settlement) is active for `accountId`. */
    hasActiveForAccount(accountId) {
        for (const flow of this.flows.values()) {
            if (!flow.settled && !flow.cancelled && flow.view.accountId === accountId) {
                return true;
            }
        }
        return false;
    }
    /** True while an Antigravity login flow (including async settlement or child teardown) is active for `dir`. */
    hasActiveForDir(dir, platform) {
        const plat = platform ?? this.options.platform ?? process.platform;
        if (this.hasTerminatingForDir(dir, plat))
            return true;
        const target = normalizeFsKey(dir, plat);
        for (const flow of this.flows.values()) {
            if (!flow.settled
                && !flow.cancelled
                && flow.resolved.row.engine === "agy"
                && (normalizeFsKey(flow.resolved.effectiveDir, plat) === target
                    || (flow.verifiedDirIdentity && normalizeFsKey(flow.verifiedDirIdentity.effectiveReal, plat) === target))) {
                return true;
            }
        }
        return false;
    }
    /** Terminates `active.child` while holding a synchronous `terminatingDirs` reservation
     * (or `stuckChildren` entry until exit/close if `killCliTree` returns `false`). */
    async killFlowChild(active, timeoutMs) {
        const child = active.child;
        if (!child)
            return true;
        active.child = undefined;
        const dirKeys = this.agyDirKeys(active);
        for (const key of dirKeys) {
            this.terminatingDirs.set(key, (this.terminatingDirs.get(key) ?? 0) + 1);
        }
        let exited = false;
        try {
            exited = await killCliTree(child, timeoutMs).catch(() => false);
        }
        finally {
            if (!exited && dirKeys.length > 0) {
                let released = false;
                const release = () => {
                    if (released)
                        return;
                    released = true;
                    for (const key of dirKeys) {
                        const set = this.stuckChildren.get(key);
                        if (!set)
                            continue;
                        set.delete(child);
                        if (set.size === 0)
                            this.stuckChildren.delete(key);
                    }
                };
                for (const key of dirKeys) {
                    let set = this.stuckChildren.get(key);
                    if (!set) {
                        set = new Set();
                        this.stuckChildren.set(key, set);
                    }
                    set.add(child);
                }
                child.once("exit", release);
                child.once("close", release);
                if (child.exitCode !== null || child.signalCode !== null)
                    release();
            }
            for (const key of dirKeys) {
                const next = (this.terminatingDirs.get(key) ?? 1) - 1;
                if (next <= 0)
                    this.terminatingDirs.delete(key);
                else
                    this.terminatingDirs.set(key, next);
            }
        }
        return exited;
    }
    async dispose() {
        this.disposed = true;
        const ids = [...this.flows.keys()];
        await Promise.all(ids.map((id) => this.cancel(id, "cancelled")));
        if (this.backgroundProbes.size > 0) {
            let timer;
            try {
                await Promise.race([
                    Promise.allSettled(this.backgroundProbes),
                    new Promise((resolve) => {
                        timer = setTimeout(resolve, 1000);
                        timer.unref?.();
                    }),
                ]);
            }
            finally {
                if (timer)
                    clearTimeout(timer);
            }
        }
    }
    async cancelForAccount(accountId) {
        const flowId = this.byAccount.get(accountId);
        if (flowId)
            await this.cancel(flowId, "cancelled");
    }
    viewOrThrowSuperseded(active) {
        if (this.flowGen.get(active.view.flowId) !== active.gen) {
            throw new Error("登录流程已被新的请求替换");
        }
        return { ...active.view };
    }
    isCurrent(active) {
        return !this.disposed
            && !active.settled
            && !active.settling
            && !active.cancelled
            && this.flows.get(active.view.flowId) === active
            && this.byAccount.get(active.view.accountId) === active.view.flowId;
    }
    ownsActive(active) {
        return !this.disposed
            && !active.settled
            && !active.cancelled
            && this.flowGen.get(active.view.flowId) === active.gen
            && this.flows.get(active.view.flowId) === active
            && this.byAccount.get(active.view.accountId) === active.view.flowId;
    }
    detachActive(active) {
        if (this.flows.get(active.view.flowId) === active) {
            this.flows.delete(active.view.flowId);
            if (this.byAccount.get(active.view.accountId) === active.view.flowId) {
                this.byAccount.delete(active.view.accountId);
            }
        }
    }
    async start(input) {
        this.disposed = false;
        const row = this.options.accounts.allResolved().find((a) => a.row.id === input.accountId);
        if (!row)
            throw new Error("账号不存在");
        const engine = row.row.engine;
        // Register the new flow BEFORE any await so concurrent starts cannot race on the same account.
        const prevId = this.byAccount.get(input.accountId);
        const prevByAccount = prevId ? this.flows.get(prevId) : undefined;
        const prevById = this.flows.get(input.flowId);
        if (prevById && prevById.view.accountId !== input.accountId) {
            throw new Error("登录流程标识已被其他账号占用");
        }
        const gen = this.nextGen++;
        const view = {
            flowId: input.flowId,
            accountId: input.accountId,
            engine,
            method: input.method,
            phase: "starting",
            expiresAt: Date.now() + FLOW_TIMEOUT_MS,
            updatedAt: Date.now(),
        };
        const accountVersion = this.options.accounts.accountVersion(input.accountId);
        const active = { view, resolved: row, settled: false, gen, accountVersion };
        this.flowGen.set(input.flowId, gen);
        if (this.flowGen.size > 500) {
            const oldest = this.flowGen.keys().next().value;
            if (oldest !== undefined && !this.flows.has(oldest))
                this.flowGen.delete(oldest);
        }
        this.flows.set(input.flowId, active);
        this.byAccount.set(input.accountId, input.flowId);
        this.emit(active);
        active.timer = setTimeout(() => {
            void this.fail(active, "expired", "登录已超时，请重试");
        }, FLOW_TIMEOUT_MS);
        active.timer.unref?.();
        const toCancel = new Set();
        if (prevByAccount && prevByAccount !== active)
            toCancel.add(prevByAccount);
        if (prevById && prevById !== active)
            toCancel.add(prevById);
        for (const old of toCancel) {
            if (old.settled || old.cancelled)
                continue;
            old.cancelled = true;
            old.settled = true;
            old.settling = false;
            this.cleanupTimers(old);
            try {
                old.cancelRpc?.();
            }
            catch { /* ignore */ }
            // Reserve terminatingDirs synchronously BEFORE removing `old` from `this.flows`.
            const killPromise = this.killFlowChild(old, 2000);
            if (this.flows.get(old.view.flowId) === old)
                this.flows.delete(old.view.flowId);
            await killPromise;
            await this.cleanupTempCwd(old);
            old.view = { ...old.view, phase: "cancelled", updatedAt: Date.now() };
            // Never emit a cancellation for the same flowId after the new flow has already published `starting`.
            if (old.view.flowId !== active.view.flowId)
                this.emit(old);
        }
        if (!this.isCurrent(active)) {
            if (this.flowGen.get(active.view.flowId) !== active.gen)
                throw new Error("登录流程已被新的请求替换");
            return this.viewOrThrowSuperseded(active);
        }
        if (engine === "agy" && this.hasTerminatingForDir(row.effectiveDir, this.options.platform)) {
            await this.fail(active, "failed", "上一次登录进程尚未退出，请稍后再试");
            return this.viewOrThrowSuperseded(active);
        }
        // Resolve CLI executable BEFORE final directory identity check to narrow the TOCTOU window.
        const executable = await this.options.findCli(engine);
        if (!this.isCurrent(active)) {
            if (this.flowGen.get(active.view.flowId) !== active.gen)
                throw new Error("登录流程已被新的请求替换");
            return this.viewOrThrowSuperseded(active);
        }
        if (!executable) {
            await this.fail(active, "failed", "找不到所选运行工具");
            return this.viewOrThrowSuperseded(active);
        }
        try {
            await this.options.accounts.prepareForUse(row);
        }
        catch {
            await this.fail(active, "failed", "无法准备账号目录");
            return this.viewOrThrowSuperseded(active);
        }
        if (!this.isCurrent(active)) {
            if (this.flowGen.get(active.view.flowId) !== active.gen)
                throw new Error("登录流程已被新的请求替换");
            return this.viewOrThrowSuperseded(active);
        }
        if (engine === "codex" && input.method === "apikey") {
            active.view = { ...active.view, phase: "code_input", updatedAt: Date.now() };
            this.emit(active);
            return this.viewOrThrowSuperseded(active);
        }
        const authEnv = await this.buildAuthEnv(row);
        if (!this.isCurrent(active)) {
            if (this.flowGen.get(active.view.flowId) !== active.gen)
                throw new Error("登录流程已被新的请求替换");
            return this.viewOrThrowSuperseded(active);
        }
        if (engine === "codex") {
            this.startCodexRpc(active, executable, input.method === "browser" ? "browser" : "device", authEnv);
        }
        else if (engine === "claude") {
            this.startClaudeCli(active, executable, input.claudeType === "console" ? "console" : "sub", authEnv);
        }
        else {
            await this.startAgyCli(active, executable, authEnv);
        }
        return this.viewOrThrowSuperseded(active);
    }
    async submit(input) {
        const active = this.flows.get(input.flowId);
        if (!active || !this.isCurrent(active))
            throw new Error("登录会话已结束");
        if (active.view.phase !== "code_input")
            throw new Error("当前阶段无法提交");
        const rawValue = input.value.trim();
        if (!rawValue || /[\r\n\0]/.test(rawValue)) {
            throw new Error("输入内容无效");
        }
        if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
            await this.fail(active, "failed", "账号配置已变更，请重新登录");
            return this.viewOrThrowSuperseded(active);
        }
        if (active.resolved.row.engine === "codex" && active.view.method === "apikey") {
            // Transition to `submitting` synchronously BEFORE any await to block concurrent duplicate submits.
            active.view = { ...active.view, phase: "submitting", error: undefined, errorCode: undefined, updatedAt: Date.now() };
            this.emit(active);
            const executable = await this.options.findCli("codex");
            if (!this.isCurrent(active)) {
                if (this.flowGen.get(active.view.flowId) !== active.gen)
                    throw new Error("登录流程已被新的请求替换");
                return this.viewOrThrowSuperseded(active);
            }
            if (!executable) {
                await this.fail(active, "failed", "找不到 Codex");
                return this.viewOrThrowSuperseded(active);
            }
            if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
                await this.fail(active, "failed", "账号配置已变更，请重新登录");
                return this.viewOrThrowSuperseded(active);
            }
            try {
                await this.options.accounts.prepareForUse(active.resolved);
            }
            catch {
                await this.fail(active, "failed", "账号目录不可用或发生冲突，请重新登录");
                return this.viewOrThrowSuperseded(active);
            }
            if (!this.isCurrent(active) || this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
                await this.fail(active, "failed", "账号配置已变更，请重新登录");
                return this.viewOrThrowSuperseded(active);
            }
            const authEnv = await this.buildAuthEnv(active.resolved);
            if (!this.isCurrent(active)) {
                if (this.flowGen.get(active.view.flowId) !== active.gen)
                    throw new Error("登录流程已被新的请求替换");
                return this.viewOrThrowSuperseded(active);
            }
            if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
                await this.fail(active, "failed", "账号配置已变更，请重新登录");
                return this.viewOrThrowSuperseded(active);
            }
            await this.submitCodexApiKey(active, executable, rawValue, authEnv);
            if (this.flowGen.get(active.view.flowId) !== active.gen) {
                throw new Error("登录流程已被新的请求替换");
            }
            return this.viewOrThrowSuperseded(active);
        }
        const code = extractAuthCode(rawValue);
        if (!code)
            throw new Error("无效的授权码或回调链接");
        if (!active.child || active.child.stdin.destroyed) {
            await this.fail(active, "expired", "登录会话已结束，请重试");
            return this.viewOrThrowSuperseded(active);
        }
        // Transition to `submitting` synchronously BEFORE any await to block concurrent duplicate submits.
        active.view = { ...active.view, phase: "submitting", error: undefined, errorCode: undefined, updatedAt: Date.now() };
        this.emit(active);
        if (active.resolved.row.engine === "agy" && !active.resolved.row.builtIn) {
            let currentIdentity;
            try {
                currentIdentity = await this.options.accounts.verifyAccountDirIdentity(active.resolved);
            }
            catch {
                await this.fail(active, "failed", "账号目录发生变更，请重新登录");
                return this.viewOrThrowSuperseded(active);
            }
            if (!this.isCurrent(active)) {
                if (this.flowGen.get(active.view.flowId) !== active.gen)
                    throw new Error("登录流程已被新的请求替换");
                return this.viewOrThrowSuperseded(active);
            }
            if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
                await this.fail(active, "failed", "账号配置已变更，请重新登录");
                return this.viewOrThrowSuperseded(active);
            }
            if (!sameAgyDirIdentity(active.verifiedDirIdentity, currentIdentity)) {
                await this.fail(active, "failed", "账号目录发生变更，请重新登录");
                return this.viewOrThrowSuperseded(active);
            }
            if (!active.child || active.child.stdin.destroyed) {
                await this.fail(active, "expired", "登录会话已结束，请重试");
                return this.viewOrThrowSuperseded(active);
            }
        }
        active.child.stdin.write(`${code}\n`);
        return this.viewOrThrowSuperseded(active);
    }
    async cancel(flowId, reason = "cancelled") {
        const active = this.flows.get(flowId);
        if (!active || active.settled || active.cancelled)
            return true;
        active.cancelled = true;
        active.settled = true;
        active.settling = false;
        this.cleanupTimers(active);
        try {
            active.cancelRpc?.();
        }
        catch {
            // ignore
        }
        // Reserve terminatingDirs synchronously BEFORE detaching from `this.flows` so `hasActiveForDir` has no gap.
        const killPromise = this.killFlowChild(active, 2000);
        this.detachActive(active);
        await killPromise;
        await this.cleanupTempCwd(active);
        active.view = { ...active.view, phase: reason, updatedAt: Date.now() };
        this.emit(active);
        return true;
    }
    cleanupTimers(active) {
        if (active.timer)
            clearTimeout(active.timer);
        if (active.urlTimer)
            clearTimeout(active.urlTimer);
        if (active.urlDebounce)
            clearTimeout(active.urlDebounce);
        active.timer = active.urlTimer = active.urlDebounce = undefined;
    }
    async cleanupTempCwd(active) {
        const dir = active.tempCwd;
        if (!dir)
            return;
        active.tempCwd = undefined;
        await removeDirBestEffort(dir);
    }
    emit(active) {
        const latestGen = this.flowGen.get(active.view.flowId);
        if (latestGen !== undefined && latestGen !== active.gen)
            return;
        if (active.lastEmittedPhase && TERMINAL_PHASES.has(active.lastEmittedPhase))
            return;
        if ((active.settled || active.settling) && !TERMINAL_PHASES.has(active.view.phase))
            return;
        active.lastEmittedPhase = active.view.phase;
        this.options.onUpdate({ ...active.view });
    }
    async succeed(active) {
        if (active.settled || active.settling || active.cancelled)
            return;
        active.settling = true;
        this.cleanupTimers(active);
        await this.killFlowChild(active, 1500);
        await this.cleanupTempCwd(active);
        if (!this.ownsActive(active))
            return;
        const finishFailed = (message) => {
            active.settled = true;
            active.settling = false;
            this.detachActive(active);
            active.view = { ...active.view, phase: "failed", errorCode: "failed", error: message, updatedAt: Date.now() };
            this.emit(active);
        };
        if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
            finishFailed("账号配置已变更，请重新登录");
            return;
        }
        if (active.resolved.row.engine === "agy" && !active.resolved.row.builtIn) {
            const platform = this.options.platform ?? process.platform;
            let currentIdentity;
            try {
                currentIdentity = await this.options.accounts.verifyAccountDirIdentity(active.resolved);
            }
            catch {
                if (!this.ownsActive(active))
                    return;
                finishFailed("账号目录发生变更，请重新登录");
                return;
            }
            if (!this.ownsActive(active))
                return;
            if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
                finishFailed("账号配置已变更，请重新登录");
                return;
            }
            if (!sameAgyDirIdentity(active.verifiedDirIdentity, currentIdentity)) {
                finishFailed("账号目录发生变更，请重新登录");
                return;
            }
            const after = await readAgyTokenFile(currentIdentity.effectiveReal, this.env, platform);
            if (!this.ownsActive(active))
                return;
            if (this.options.accounts.accountVersion(active.view.accountId) !== active.accountVersion) {
                finishFailed("账号配置已变更，请重新登录");
                return;
            }
            if (!after) {
                finishFailed("登录完成但未在隔离目录检测到凭据文件，请检查 Antigravity CLI 版本");
                return;
            }
            const before = active.initialAgyToken;
            if (before) {
                const updated = after.fileName !== before.fileName
                    || after.fingerprint !== before.fingerprint
                    || after.mtimeMs !== before.mtimeMs
                    || (before.ino > 0 && after.ino !== before.ino);
                if (!updated) {
                    finishFailed("登录完成但隔离目录凭据未更新，请检查 Antigravity CLI 版本");
                    return;
                }
            }
        }
        active.settled = true;
        active.settling = false;
        this.detachActive(active);
        this.options.accounts.markStatus(active.view.accountId, "ok", undefined, { resetQuota: true });
        const probe = this.options.accounts
            .probeAll({ id: active.view.accountId, includeQuota: true, emit: true, force: true })
            .catch(() => { });
        this.backgroundProbes.add(probe);
        void probe.finally(() => { this.backgroundProbes.delete(probe); });
        active.view = { ...active.view, phase: "succeeded", error: undefined, errorCode: undefined, updatedAt: Date.now() };
        this.emit(active);
    }
    async fail(active, code, message) {
        if (active.settled || active.settling || active.cancelled)
            return;
        active.settling = true;
        this.cleanupTimers(active);
        await this.killFlowChild(active, 1500);
        await this.cleanupTempCwd(active);
        if (!this.ownsActive(active))
            return;
        active.settled = true;
        active.settling = false;
        this.detachActive(active);
        active.view = { ...active.view, phase: "failed", errorCode: code, error: message, updatedAt: Date.now() };
        this.emit(active);
    }
    async buildAuthEnv(resolved) {
        const env = this.options.accounts.buildIsolatedEnv(resolved, this.env);
        const platform = this.options.platform ?? process.platform;
        const proxyEnv = await (this.options.systemProxy ?? systemProxyEnvironment)(platform, env).catch(() => ({}));
        return { ...env, ...proxyEnv };
    }
    startCodexRpc(active, executable, mode, env) {
        const child = spawnCli(executable, ["app-server"], { env, stdio: ["pipe", "pipe", "pipe"] });
        active.child = child;
        let buf = "";
        let loginId;
        const send = (payload) => {
            if (!child.stdin.destroyed)
                child.stdin.write(`${JSON.stringify(payload)}\n`);
        };
        active.cancelRpc = () => {
            if (loginId)
                send({ jsonrpc: "2.0", id: 99, method: "account/login/cancel", params: { loginId } });
        };
        active.urlTimer = setTimeout(() => {
            if (!active.settled && active.view.phase === "starting") {
                void this.fail(active, "timeout", "获取登录信息超时");
            }
        }, URL_READY_TIMEOUT_MS);
        active.urlTimer.unref?.();
        const handleLine = (line) => {
            if (active.settled || !line.trim())
                return;
            let msg;
            try {
                msg = JSON.parse(line);
            }
            catch {
                return;
            }
            if (msg.id === 1) {
                if (msg.error || msg.result === undefined) {
                    void this.fail(active, "failed", "Codex 初始化失败");
                    return;
                }
                send({ jsonrpc: "2.0", method: "initialized" });
                send({
                    jsonrpc: "2.0",
                    id: 2,
                    method: "account/login/start",
                    params: { type: mode === "browser" ? "chatgpt" : "chatgptDeviceCode" },
                });
                return;
            }
            if (msg.id === 2) {
                if (active.urlTimer) {
                    clearTimeout(active.urlTimer);
                    active.urlTimer = undefined;
                }
                const err = msg.error;
                if (err) {
                    const text = String(err.message ?? "");
                    if (/device code login is not enabled|device code request failed with status 40[34]/i.test(text)) {
                        void this.fail(active, "device_code_disabled", "登录失败：请在 ChatGPT 安全设置开启设备码登录");
                    }
                    else {
                        void this.fail(active, "failed", "Codex 登录启动失败");
                    }
                    return;
                }
                const res = msg.result;
                loginId = typeof res?.loginId === "string" ? res.loginId : undefined;
                const type = res?.type;
                if (type === "chatgptDeviceCode") {
                    const url = String(res?.verificationUrl ?? "");
                    const userCode = String(res?.userCode ?? "").trim();
                    if (!CODEX_URL_RE.test(url) || !userCode) {
                        void this.fail(active, "failed", "Codex 返回了无效的设备码");
                        return;
                    }
                    active.view = { ...active.view, phase: "device_code", url, userCode, updatedAt: Date.now() };
                    this.emit(active);
                }
                else if (type === "chatgpt") {
                    const url = String(res?.authUrl ?? "");
                    if (!CODEX_URL_RE.test(url)) {
                        void this.fail(active, "failed", "Codex 返回了无效的登录链接");
                        return;
                    }
                    active.view = { ...active.view, phase: "browser", url, updatedAt: Date.now() };
                    this.emit(active);
                }
                else {
                    void this.fail(active, "failed", "Codex 返回了不支持的登录方式");
                }
                return;
            }
            if (msg.method === "account/login/completed") {
                const params = msg.params;
                if (loginId && params?.loginId && params.loginId !== loginId)
                    return;
                if (params?.success)
                    void this.succeed(active);
                else
                    void this.fail(active, "failed", "Codex 登录失败");
            }
        };
        child.stdout.setEncoding("utf8");
        child.stdout.on("data", (chunk) => {
            buf += chunk;
            let idx;
            while ((idx = buf.indexOf("\n")) >= 0) {
                handleLine(buf.slice(0, idx));
                buf = buf.slice(idx + 1);
            }
        });
        child.on("error", () => void this.fail(active, "failed", "无法启动 Codex"));
        child.on("close", (code) => {
            if (!active.settled) {
                void this.fail(active, "failed", code === 0 ? "登录已结束" : "Codex 登录中断");
            }
        });
        send({
            jsonrpc: "2.0",
            id: 1,
            method: "initialize",
            params: { clientInfo: { name: "nexbot", version: "1.0.0" }, capabilities: {} },
        });
    }
    async submitCodexApiKey(active, executable, apiKey, env) {
        const child = spawnCli(executable, ["login", "--with-api-key"], { env, stdio: ["pipe", "pipe", "pipe"] });
        active.child = child;
        // Drain stderr without ever forwarding raw output (it could echo the API key).
        child.stderr.resume();
        await new Promise((resolve) => {
            let done = false;
            const finish = (settle) => {
                if (done)
                    return;
                done = true;
                void settle()
                    .catch((err) => this.fail(active, "failed", err instanceof Error ? err.message : "API Key 验证失败"))
                    .then(resolve, resolve);
            };
            child.on("error", () => {
                finish(() => this.fail(active, "failed", "无法启动 Codex"));
            });
            child.on("close", (code) => {
                finish(() => (code === 0
                    ? this.succeed(active)
                    : this.fail(active, "invalid_key", "API Key 无效或验证失败")));
            });
            child.stdin.write(`${apiKey}\n`);
            child.stdin.end();
        });
    }
    startClaudeCli(active, executable, claudeType, baseEnv) {
        const env = { ...baseEnv };
        if ((this.options.platform ?? process.platform) !== "win32")
            env.BROWSER = "true";
        const args = ["auth", "login", claudeType === "console" ? "--console" : "--claudeai"];
        const child = spawnCli(executable, args, { env, stdio: ["pipe", "pipe", "pipe"] });
        active.child = child;
        this.wireCodeUrlCli(active, child, CLAUDE_URL_RE, "Claude Code");
    }
    async startAgyCli(active, executable, baseEnv) {
        const platform = this.options.platform ?? process.platform;
        let verified;
        if (!active.resolved.row.builtIn) {
            try {
                verified = await this.options.accounts.verifyAccountDirIdentity(active.resolved);
            }
            catch {
                await this.fail(active, "failed", "账号目录无效或发生冲突，请重新登录");
                return;
            }
            if (!this.isCurrent(active))
                return;
            active.verifiedDirIdentity = verified;
            const existing = await readAgyTokenFile(verified.effectiveReal, this.env, platform);
            if (!this.isCurrent(active))
                return;
            active.initialAgyToken = existing
                ? { fileName: existing.fileName, fingerprint: existing.fingerprint, mtimeMs: existing.mtimeMs, ino: existing.ino }
                : null;
        }
        let tempCwd;
        try {
            tempCwd = await mkdtemp(path.join(os.tmpdir(), "nexbot-agy-login-"));
            if (process.platform !== "win32")
                await chmod(tempCwd, 0o700);
        }
        catch {
            if (tempCwd)
                await removeDirBestEffort(tempCwd);
            await this.fail(active, "failed", "无法准备登录临时目录");
            return;
        }
        if (!this.isCurrent(active)) {
            await removeDirBestEffort(tempCwd);
            return;
        }
        if (verified) {
            let rechecked;
            try {
                rechecked = await this.options.accounts.verifyAccountDirIdentity(active.resolved);
            }
            catch {
                await removeDirBestEffort(tempCwd);
                await this.fail(active, "failed", "账号目录发生变更，请重新登录");
                return;
            }
            if (!this.isCurrent(active)) {
                await removeDirBestEffort(tempCwd);
                return;
            }
            if (!sameAgyDirIdentity(verified, rechecked)) {
                await removeDirBestEffort(tempCwd);
                await this.fail(active, "failed", "账号目录发生变更，请重新登录");
                return;
            }
        }
        active.tempCwd = tempCwd;
        const env = { ...baseEnv };
        if (platform !== "win32") {
            delete env.DISPLAY;
            delete env.WAYLAND_DISPLAY;
        }
        if (verified) {
            assignEnvVars(env, { GEMINI_HOME: verified.geminiReal, ANTIGRAVITY_CLI_CONFIG_DIR: verified.effectiveReal }, platform);
        }
        env.AGY_CLI_DISABLE_AUTO_UPDATE = "true";
        env.PYTHONUNBUFFERED = "1";
        const api = platform === "win32" ? path.win32 : path.posix;
        const launchArgs = verified
            ? ["--gemini-dir", verified.geminiReal, "--app-data-dir", api.basename(verified.effectiveReal) || "antigravity-cli"]
            : this.options.accounts.extraLaunchArgs(active.resolved);
        const args = ["acp", "--login", ...launchArgs];
        let child;
        try {
            child = spawnCli(executable, args, { cwd: tempCwd, env, stdio: ["pipe", "pipe", "pipe"] });
        }
        catch {
            await this.fail(active, "failed", "无法启动 Antigravity CLI");
            return;
        }
        active.child = child;
        this.wireCodeUrlCli(active, child, GOOGLE_URL_RE, "Antigravity CLI");
    }
    wireCodeUrlCli(active, child, urlPattern, label) {
        let combined = "";
        let submitTail = "";
        let sawNetworkError = false;
        active.urlTimer = setTimeout(() => {
            if (!active.settled && !active.settling && active.view.phase === "starting") {
                void this.fail(active, "timeout", `获取 ${label} 登录链接超时`);
            }
        }, URL_READY_TIMEOUT_MS);
        active.urlTimer.unref?.();
        const emitUrl = (candidate) => {
            if (active.settled || active.settling || active.view.url || !isSafeHttpsUrl(candidate))
                return;
            if (active.urlTimer) {
                clearTimeout(active.urlTimer);
                active.urlTimer = undefined;
            }
            if (active.urlDebounce) {
                clearTimeout(active.urlDebounce);
                active.urlDebounce = undefined;
            }
            active.view = { ...active.view, phase: "code_input", url: candidate, updatedAt: Date.now() };
            this.emit(active);
        };
        const scan = (chunk) => {
            if (active.settled || active.settling)
                return;
            const clean = chunk.replace(ANSI_RE, "");
            if (active.view.phase === "submitting" && !sawNetworkError) {
                submitTail = (submitTail + clean).slice(-512);
                if (NETWORK_ERROR_RE.test(submitTail))
                    sawNetworkError = true;
            }
            if (active.view.url)
                return;
            combined += clean;
            if (combined.length > 64_000)
                combined = combined.slice(-32_000);
            const match = urlPattern.exec(combined);
            if (!match)
                return;
            const endIdx = match.index + match[0].length;
            const terminated = endIdx < combined.length && /[\s"'<>)\r\n]/.test(combined[endIdx]);
            if (terminated) {
                emitUrl(match[0]);
            }
            else {
                // Wait briefly in case the URL is split across adjacent stdout/stderr chunks.
                if (active.urlDebounce)
                    clearTimeout(active.urlDebounce);
                active.urlDebounce = setTimeout(() => {
                    const latest = urlPattern.exec(combined);
                    if (latest)
                        emitUrl(latest[0]);
                }, 250);
                active.urlDebounce.unref?.();
            }
        };
        child.stdout.setEncoding("utf8");
        child.stderr.setEncoding("utf8");
        child.stdout.on("data", scan);
        child.stderr.on("data", scan);
        child.on("error", () => void this.fail(active, "failed", `无法启动 ${label}`));
        child.on("close", (code) => {
            if (active.settled || active.settling)
                return;
            if (code === 0)
                void this.succeed(active);
            else if (active.view.phase === "submitting") {
                if (sawNetworkError)
                    void this.fail(active, "timeout", `连接 ${label} 登录服务失败，请检查网络或代理`);
                else
                    void this.fail(active, "invalid_code", "授权码无效或已过期");
            }
            else
                void this.fail(active, "failed", `${label} 登录失败`);
        });
    }
}
