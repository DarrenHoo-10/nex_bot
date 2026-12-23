// The computer side of the Claude hooks (plan 7.1 and 7.3): a listener on a
// local named pipe / unix socket that the plugin's hook.mjs talks to. A
// permission prompt or an AskUserQuestion of a Claude session that nex_bot
// started becomes a `cli.request` for Core; the answer Core relays comes back
// through `answer()` and is handed to the waiting hook. Turn ends (the Stop
// hook, a status change, a Codex task_complete) become `cli.turn`.
//
// Claude's native permission prompt can be answered while PermissionRequest
// waits. PreToolUse collects questions before that prompt. When the feature is
// paused or off, the token is wrong or the request expires, the hook passes.
// When only the link to Core drops, the request stays open and is announced
// again once Core is back, so the card still reaches the phone.
import { createHmac, randomBytes, randomUUID, timingSafeEqual } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, readFileSync, renameSync, unlinkSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { CLI_LIMITS, cliRef, parseCliRef, } from "../../../shared/cli-agents.ts";
import { detectDirectAgentCliBypass, directAgentCliBypassError } from "../../../shared/cli-team.ts";
import { isAllowedNativeCommand, NATIVE_HOOK_TEAM_COMMANDS, NATIVE_MUTATING_TEAM_COMMANDS, parseNativeCallerEvidence } from "./native-identity.ts";
import { CLAUDE_NEX_MCP_SERVER, isPathWithinWorkspace, isSafeAutoApproveNexCommand, NEX_MCP_TOOL_NAMES } from "./team-cli.ts";
import { clipUnits, summarizeInput } from "./items.ts";
import { quietPortCandidates, systemPortRanges } from "./quiet-port.ts";
const HOOK_HTTP_DEFAULT_SCOPE = "__default__";
const HOOK_HTTP_REBIND_DELAYS_MS = [0, 250, 500, 1000, 2000];
const HOOK_HTTP_QUIET_TRIES = 12;
/** A request stays open this long. Claude Code ends the hook at 1800 s (hooks.json), so ours ends first. */
export const REQUEST_TTL_MS = 1_790_000;
const FIRST_LINE_MS = 10_000;
const LINE_LIMIT = 1024 * 1024;
const TURN_DEDUPE_MS = 10_000;
export class HookError extends Error {
    code;
    constructor(code, message) {
        super(message ?? code);
        this.code = code;
    }
}
/** The plugin directory: NEX_CLI_PLUGIN_PATH, then `cli-agents-plugin/` beside the executor's
 * `client-node/` folder (the packaged layout, like herdr-core), then `plugin/` next to this
 * source file. Null when none has a plugin manifest. */
export function locateHookPlugin(options = {}) {
    const env = options.env ?? process.env;
    const here = path.dirname(fileURLToPath(options.moduleUrl ?? import.meta.url));
    const candidates = [env.NEX_CLI_PLUGIN_PATH?.trim(), path.resolve(here, "..", "cli-agents-plugin"), path.join(here, "plugin")];
    for (const candidate of candidates) {
        if (candidate && existsSync(path.join(candidate, ".claude-plugin", "plugin.json")))
            return path.resolve(candidate);
    }
    return null;
}
/** The hook events of the plugin and how each runs (as in plugin/hooks/hooks.json). */
const HOOK_EVENTS = [
    { event: "PreToolUse", mode: "question", matcher: "AskUserQuestion", timeout: 1800, async: false },
    { event: "PreToolUse", mode: "nex_pre", matcher: `Bash|PowerShell|mcp__${CLAUDE_NEX_MCP_SERVER}__.*`, timeout: 10, async: false },
    { event: "PermissionRequest", mode: "permission", matcher: "*", timeout: 1800, async: false },
    { event: "PostToolUse", mode: "post", matcher: "*", timeout: 10, async: true },
    { event: "Stop", mode: "stop", matcher: undefined, timeout: 10, async: true },
];
/** The hooks.json Windows terminals get. Claude Code on Windows runs a hook command in Git Bash when it
 * finds one and in PowerShell otherwise, where the POSIX command of plugin/hooks/hooks.json does not
 * parse (and a failing PermissionRequest hook then denies the call). `shell: "powershell"` runs it in
 * PowerShell either way; it always exits 0, so a hook that cannot reach nex_bot leaves the prompt to the
 * terminal. Checked with Claude Code 2.1.331 on Windows 11, with and without Git Bash.
 *
 * NEXBOT_HOOK_NODE is the client executable, a GUI-subsystem program, and Windows PowerShell does not wait
 * for one: without the pipe it exited before hook.mjs started, Claude Code took the silent exit as "no
 * decision", and an AskUserQuestion then reached nex_bot twice (PreToolUse and PermissionRequest).
 * Piping the output makes PowerShell wait for the hook and pass its answer on; stdin still reaches it.
 * hook.mjs writes ASCII only, so PowerShell's console encoding cannot change the answer. */
export function windowsHooksJson() {
    const hooks = {};
    for (const entry of HOOK_EVENTS) {
        const command = `if ($env:NEXBOT_HOOK_NODE) { $env:ELECTRON_RUN_AS_NODE = '1'; & $env:NEXBOT_HOOK_NODE "\${CLAUDE_PLUGIN_ROOT}/hooks/hook.mjs" ${entry.mode} | Write-Output }; exit 0`;
        (hooks[entry.event] ??= []).push({
            ...(entry.matcher ? { matcher: entry.matcher } : {}),
            hooks: [{ type: "command", shell: "powershell", command, ...(entry.async ? { async: true } : {}), timeout: entry.timeout }],
        });
    }
    return JSON.stringify({ hooks }, null, 2) + "\n";
}
/** The plugin a Claude terminal on this platform gets: the shipped one on macOS and Linux; on Windows a copy
 * in `dataDir` whose hooks.json runs in PowerShell (see windowsHooksJson). Files are rewritten only when they
 * differ. Falls back to the shipped plugin when the copy cannot be written. */
export function platformPlugin(source, dataDir, platform = process.platform) {
    if (platform !== "win32")
        return source;
    const target = path.join(dataDir, "cli-agents-plugin");
    try {
        const skillSource = path.join(source, "skills", "nex", "SKILL.md");
        const files = [
            { to: path.join(".claude-plugin", "plugin.json"), text: readFileSync(path.join(source, ".claude-plugin", "plugin.json"), "utf8") },
            { to: path.join("hooks", "hook.mjs"), text: readFileSync(path.join(source, "hooks", "hook.mjs"), "utf8") },
            { to: path.join("hooks", "hooks.json"), text: windowsHooksJson() },
            ...(existsSync(skillSource) ? [{ to: path.join("skills", "nex", "SKILL.md"), text: readFileSync(skillSource, "utf8") }] : []),
        ];
        for (const file of files) {
            const to = path.join(target, file.to);
            let current = null;
            try {
                current = readFileSync(to, "utf8");
            }
            catch {
                // not written yet
            }
            if (current === file.text)
                continue;
            mkdirSync(path.dirname(to), { recursive: true });
            const temp = `${to}.${process.pid}.tmp`;
            writeFileSync(temp, file.text);
            renameSync(temp, to);
        }
        return target;
    }
    catch {
        return source;
    }
}
/** Numbers the turns of each session and reports `cli.turn` once per turn end,
 * whichever of the hook, the status fallback and the Codex rollout saw it. */
export class TurnTracker {
    emit;
    now;
    dedupeMs;
    last = new Map();
    counts = new Map();
    constructor(emit, now = Date.now, dedupeMs = TURN_DEDUPE_MS) {
        this.emit = emit;
        this.now = now;
        this.dedupeMs = dedupeMs;
    }
    /** Returns false when nothing was sent (a repeat, or no link to Core). */
    report(ref, reason, source, options = {}) {
        const at = this.now();
        const endedAt = options.endedAt ?? at;
        const previous = this.last.get(ref);
        if (previous) {
            if (endedAt <= previous.endedAt)
                return false;
            // The status fallback guesses; any report close before it is the real one. A Stop hook that
            // comes right after the fallback is the same turn.
            if (source === "status" && at - previous.at < this.dedupeMs)
                return false;
            if (source === "stop" && previous.source === "status" && at - previous.at < 5000)
                return false;
        }
        const turn = (this.counts.get(ref) ?? 0) + 1;
        const sent = this.emit({
            type: "cli.turn",
            ref,
            turn,
            endedAt,
            reason,
            ...(options.error ? { error: clipUnits(options.error, CLI_LIMITS.turnError) } : {}),
        });
        if (!sent)
            return false;
        this.counts.set(ref, turn);
        this.last.set(ref, { at, endedAt, source });
        return true;
    }
    forget(ref) {
        this.last.delete(ref);
        this.counts.delete(ref);
    }
}
/** The tool's arguments as a card shows them: indented JSON, a string as it is. */
export function requestDetail(input) {
    if (input === undefined || input === null)
        return undefined;
    let text;
    try {
        text = typeof input === "string" ? input : (JSON.stringify(input, null, 2) ?? "");
    }
    catch {
        return undefined;
    }
    if (!text || text === "{}")
        return undefined;
    return clipUnits(text, CLI_LIMITS.requestDetail);
}
const isRec = (value) => typeof value === "object" && value !== null && !Array.isArray(value);
function canonical(value) {
    if (Array.isArray(value))
        return `[${value.map(canonical).join(",")}]`;
    if (isRec(value)) {
        return `{${Object.keys(value)
            .sort()
            .map((key) => `${JSON.stringify(key)}:${canonical(value[key])}`)
            .join(",")}}`;
    }
    return JSON.stringify(value) ?? "null";
}
/** The questions of an AskUserQuestion, or null when they do not fit what Core accepts (the card is then skipped). */
function questionsOf(input) {
    if (!isRec(input) || !Array.isArray(input.questions))
        return null;
    const list = input.questions;
    if (list.length < 1 || list.length > CLI_LIMITS.requestQuestions)
        return null;
    const out = [];
    const seen = new Set();
    for (const entry of list) {
        if (!isRec(entry) || typeof entry.question !== "string" || !entry.question || entry.question.length > CLI_LIMITS.requestQuestion)
            return null;
        if (seen.has(entry.question) || entry.question === "__proto__")
            return null;
        seen.add(entry.question);
        if (!Array.isArray(entry.options) || entry.options.length > CLI_LIMITS.requestOptions)
            return null;
        const options = [];
        for (const option of entry.options) {
            if (!isRec(option) || typeof option.label !== "string" || !option.label || option.label.length > CLI_LIMITS.requestOption)
                return null;
            options.push({
                label: option.label,
                ...(typeof option.description === "string" && option.description ? { description: clipUnits(option.description, CLI_LIMITS.requestDescription) } : {}),
            });
        }
        out.push({
            question: entry.question,
            ...(typeof entry.header === "string" && entry.header ? { header: clipUnits(entry.header, CLI_LIMITS.requestOption) } : {}),
            options,
            ...(entry.multiSelect === true ? { multiSelect: true } : {}),
        });
    }
    return out;
}
export class HookServer {
    options;
    platform;
    secret;
    pipePath;
    pending = new Map();
    /** closes Core did not hear because the link was down; sent by relink() */
    unsent = [];
    sockets = new Set();
    refAliases = new Map();
    server = null;
    httpServer = null;
    httpExtraServers = [];
    httpAddress = null;
    httpBoundPort = null;
    initialSavedHttpPort = null;
    httpConflict = null;
    starting = null;
    closed = false;
    refused = 0;
    nativeToken = null;
    nativeTokenEpoch = 0;
    /** Issues a fresh link-scoped native token, structurally isolated from managed session tokens. */
    issueNativeToken() {
        this.nativeTokenEpoch += 1;
        this.nativeToken = `native.${randomBytes(32).toString("hex")}`;
        return this.nativeToken;
    }
    /** Immediately revokes the active native token (on link loss, relink rotation, scope switch, or close). */
    revokeNativeToken() {
        this.nativeToken = null;
        this.nativeTokenEpoch += 1;
    }
    acceptsNativeToken(token) {
        if (!this.nativeToken ||
            typeof token !== "string" ||
            token.length !== this.nativeToken.length ||
            !this.linked() ||
            !this.options.active() ||
            this.closed) {
            return false;
        }
        const given = Buffer.from(token);
        const expected = Buffer.from(this.nativeToken);
        return given.length === expected.length && timingSafeEqual(given, expected);
    }
    async invokeNativeCall(tokenEpoch, command, args, rawCaller, requestId) {
        const isTokenValid = () => !this.closed &&
            this.options.active() &&
            this.linked() &&
            this.nativeToken !== null &&
            this.nativeTokenEpoch === tokenEpoch;
        if (!isTokenValid()) {
            this.refused += 1;
            return { ok: false, error: "原生会话凭据已失效，请检查本机 NexBot 连接状态" };
        }
        if (typeof command !== "string" || !isRec(args)) {
            return { ok: false, error: "协作命令参数无效" };
        }
        if (args.ref !== undefined || args.native !== undefined) {
            this.refused += 1;
            return { ok: false, error: "不允许在命令参数中指定会话身份或原生标志" };
        }
        const caller = parseNativeCallerEvidence(rawCaller);
        if (!caller) {
            this.refused += 1;
            return { ok: false, error: "缺少有效的原生会话身份证据，已拒绝调用" };
        }
        if (!isAllowedNativeCommand(caller.source, command)) {
            this.refused += 1;
            return { ok: false, error: `原生会话不支持命令: ${command}` };
        }
        if (!this.options.nativeCall) {
            return { ok: false, error: "原生协作功能未就绪" };
        }
        try {
            const result = await this.options.nativeCall(command, args, caller, { requestId, isTokenValid });
            if (!isTokenValid()) {
                const effectiveId = result.requestId ?? requestId;
                const alreadyUncertain = result.uncertain === true || result.status === "unknown";
                if (alreadyUncertain || (NATIVE_MUTATING_TEAM_COMMANDS.has(command) && result.ok === true)) {
                    const base = "操作已发出但连接或登录状态已变更，结果未知，请勿重复派发，请运行 `nex status` 或 `nex inbox` 核对状态";
                    return {
                        ok: false,
                        status: "unknown",
                        uncertain: true,
                        ...(effectiveId ? { requestId: effectiveId } : {}),
                        error: effectiveId ? `${base}（requestId: ${effectiveId}）` : base,
                    };
                }
                return {
                    ok: false,
                    ...(effectiveId ? { requestId: effectiveId } : {}),
                    error: "NexBot 连接或登录状态已变更，请求未发出",
                };
            }
            return result;
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : "原生协作命令执行失败" };
        }
    }
    constructor(options) {
        this.options = options;
        this.platform = options.platform ?? process.platform;
        this.secret = loadSecret(options.dir);
        const name = `nexbot-hook-${this.mac("pipe", "").slice(0, 16)}`;
        this.pipePath = this.platform === "win32" ? `\\\\.\\pipe\\${name}` : path.join(options.socketDir ?? os.tmpdir(), `${name}.sock`);
    }
    /** The address hook.mjs and `nex` connect to (NEXBOT_HOOK_PIPE / NEX_PIPE). */
    get pipe() {
        return this.pipePath;
    }
    /** Optional loopback HTTP fallback URL (NEX_HTTP) for restricted sandboxes. */
    get httpUrl() {
        return this.httpAddress;
    }
    /** Bound loopback HTTP fallback port when active, else null. */
    get httpPort() {
        return this.httpBoundPort;
    }
    /** All bound loopback HTTP fallback ports (primary + recovered conflict-era fallback ports) (S2.33). */
    get httpPorts() {
        const out = [];
        if (this.httpBoundPort !== null)
            out.push(this.httpBoundPort);
        for (const extra of this.httpExtraServers) {
            if (!out.includes(extra.port))
                out.push(extra.port);
        }
        return out;
    }
    /** Scope key this HookServer instance belongs to (S2.33). */
    get scopeKey() {
        return this.options.scopeKey ?? HOOK_HTTP_DEFAULT_SCOPE;
    }
    /** Set when a previously persisted port could not be reclaimed and a fallback port was chosen without overwriting the saved mapping (S2.33). */
    get httpPortConflict() {
        return this.httpConflict;
    }
    /** Reports whether pipe and persisted HTTP fallback endpoints were successfully reclaimed for surviving terminals (R09). */
    endpointStatus() {
        const listening = this.server !== null && !this.closed;
        const httpEnabled = this.options.enableHttpFallback ?? this.platform === "win32";
        const expectedHttpPort = this.initialSavedHttpPort;
        const actualHttpPort = !this.closed ? this.httpBoundPort : null;
        const pipeReclaimed = listening;
        const httpReclaimed = !httpEnabled
            ? true
            : expectedHttpPort !== null
                ? actualHttpPort === expectedHttpPort && this.httpConflict === null
                : actualHttpPort !== null;
        return {
            listening,
            expectedPipe: this.pipePath,
            actualPipe: listening ? this.pipePath : null,
            pipeReclaimed,
            httpEnabled,
            expectedHttpPort,
            actualHttpPort,
            expectedHttpUrl: expectedHttpPort !== null ? `http://127.0.0.1:${expectedHttpPort}` : null,
            actualHttpUrl: !this.closed ? this.httpAddress : null,
            httpReclaimed,
            reclaimed: pipeReclaimed && httpReclaimed,
        };
    }
    /** How many connections were turned away for a bad token. */
    get refusals() {
        return this.refused;
    }
    get pendingCount() {
        return this.pending.size;
    }
    /** Open requests of one session. */
    pendingFor(ref) {
        let count = 0;
        for (const pending of this.pending.values())
            if (pending.ref === ref)
                count += 1;
        return count;
    }
    linked() {
        return (this.options.linked ?? this.options.active)();
    }
    log(level, message) {
        try {
            this.options.log?.(level, `hooks: ${message}`);
        }
        catch {
            // logging must not break the server
        }
    }
    mac(purpose, value) {
        return createHmac("sha256", this.secret).update(`nexbot-hook\0${purpose}\0${value}`).digest("hex");
    }
    /** The token of one session: `<mac>.<native id>` (Claude hooks). It is only good while the session's terminal lives. */
    tokenFor(ref) {
        return `${this.mac("token", ref)}.${ref.slice(ref.indexOf(":") + 1)}`;
    }
    /** Engine-qualified session credential for `NEX_SESSION` (works for claude, codex, and agy). */
    sessionTokenFor(ref) {
        return `${this.mac("session", ref)}.${ref}`;
    }
    /** The variables the terminal of a Claude session gets. */
    environment(ref, node) {
        return { NEXBOT_HOOK_NODE: node, NEXBOT_HOOK_PIPE: this.pipePath, NEXBOT_HOOK_TOKEN: this.tokenFor(ref) };
    }
    refFor(token) {
        if (typeof token !== "string" || token.length > 400)
            return null;
        const dot = token.indexOf(".");
        if (dot !== 64)
            return null;
        let ref;
        try {
            ref = cliRef("claude", token.slice(dot + 1));
        }
        catch {
            return null;
        }
        const given = Buffer.from(token.slice(0, dot));
        const expected = Buffer.from(this.mac("token", ref));
        if (given.length !== expected.length || !timingSafeEqual(given, expected))
            return null;
        return ref;
    }
    /** Maps a pre-assigned launch ref (e.g. AGY before session/new returns) to its final session ref. */
    aliasSession(from, to) {
        if (this.refAliases.size >= 500 && !this.refAliases.has(from)) {
            const oldest = this.refAliases.keys().next().value;
            if (oldest !== undefined)
                this.refAliases.delete(oldest);
        }
        this.refAliases.set(from, to);
    }
    /** Validates either an engine-qualified `NEX_SESSION` token or a legacy Claude hook token. */
    refForSession(token) {
        if (typeof token !== "string" || token.length > 512)
            return null;
        const dot = token.indexOf(".");
        if (dot !== 64)
            return null;
        const rest = token.slice(dot + 1);
        const parsed = parseCliRef(rest);
        if (parsed) {
            const ref = cliRef(parsed.engine, parsed.nativeId);
            const given = Buffer.from(token.slice(0, dot));
            const expected = Buffer.from(this.mac("session", ref));
            if (given.length === expected.length && timingSafeEqual(given, expected)) {
                return this.refAliases.get(ref) ?? ref;
            }
        }
        const legacy = this.refFor(token);
        return legacy ? (this.refAliases.get(legacy) ?? legacy) : null;
    }
    // -- listening ------------------------------------------------------------------
    start() {
        this.starting ??= this.listen().catch((error) => {
            this.starting = null;
            throw error;
        });
        return this.starting;
    }
    async listen() {
        if (this.closed)
            return;
        if (this.platform !== "win32")
            await this.clearStaleSocket();
        const server = net.createServer((socket) => this.onConnection(socket));
        await new Promise((resolve, reject) => {
            server.once("error", reject);
            server.listen(this.pipePath, () => {
                server.off("error", reject);
                resolve();
            });
        });
        server.on("error", (error) => this.log("warn", `listener error: ${String(error)}`));
        if (this.platform !== "win32") {
            try {
                chmodSync(this.pipePath, 0o600);
            }
            catch {
                // the directory is private enough, and the token is still required
            }
        }
        if (this.closed) {
            server.close();
            return;
        }
        this.server = server;
        if (this.options.enableHttpFallback ?? this.platform === "win32") {
            await this.listenHttpFallback().catch((error) => this.log("debug", `http fallback unavailable: ${String(error)}`));
        }
    }
    httpStateFile() {
        return path.join(this.options.dir, "hook-http.json");
    }
    readHttpStateMap() {
        try {
            const parsed = JSON.parse(readFileSync(this.httpStateFile(), "utf8"));
            if (!isRec(parsed))
                return {};
            if (parsed.version === 2 && isRec(parsed.scopes)) {
                const out = {};
                for (const [k, v] of Object.entries(parsed.scopes)) {
                    if (isRec(v) && typeof v.port === "number" && Number.isInteger(v.port) && v.port > 0 && v.port < 65536) {
                        const rawFallbacks = Array.isArray(v.fallbackPorts) ? v.fallbackPorts : [];
                        const fallbackPorts = Array.from(new Set(rawFallbacks.filter((p) => typeof p === "number" && Number.isInteger(p) && p > 0 && p < 65536 && p !== v.port)));
                        out[k] = {
                            port: v.port,
                            updatedAt: typeof v.updatedAt === "number" ? v.updatedAt : 0,
                            ...(fallbackPorts.length > 0 ? { fallbackPorts } : {}),
                        };
                    }
                }
                return out;
            }
            if (parsed.version === 1 && typeof parsed.port === "number" && Number.isInteger(parsed.port) && parsed.port > 0 && parsed.port < 65536) {
                const key = typeof parsed.scopeKey === "string" && parsed.scopeKey ? parsed.scopeKey : HOOK_HTTP_DEFAULT_SCOPE;
                return { [key]: { port: parsed.port, updatedAt: 0 } };
            }
            return {};
        }
        catch {
            return {};
        }
    }
    loadSavedHttpEntry() {
        const scopes = this.readHttpStateMap();
        return scopes[this.scopeKey] ?? null;
    }
    writeHttpStateMap(scopes) {
        const file = this.httpStateFile();
        const state = { version: 2, scopes };
        const temp = `${file}.${process.pid}.${randomBytes(4).toString("hex")}.tmp`;
        try {
            mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
            writeFileSync(temp, JSON.stringify(state), { encoding: "utf8", mode: 0o600 });
            renameSync(temp, file);
        }
        catch (error) {
            this.log("warn", `failed to persist hook http port: ${String(error)}`);
            try {
                unlinkSync(temp);
            }
            catch { /* ignore */ }
            // Never publish an unpersisted fallback port that cannot be recovered across restarts (S2.33).
            throw error;
        }
    }
    saveHttpPort(port) {
        const scopes = this.readHttpStateMap();
        const existingFallbacks = (scopes[this.scopeKey]?.fallbackPorts ?? []).filter((p) => p !== port);
        scopes[this.scopeKey] = {
            port,
            updatedAt: (this.options.now ?? Date.now)(),
            ...(existingFallbacks.length > 0 ? { fallbackPorts: existingFallbacks } : {}),
        };
        this.writeHttpStateMap(scopes);
    }
    recordFallbackHttpPort(primaryPort, fallbackPort) {
        if (fallbackPort === primaryPort)
            return;
        const scopes = this.readHttpStateMap();
        const existing = scopes[this.scopeKey];
        const basePort = existing?.port ?? primaryPort;
        const prevFallbacks = (existing?.fallbackPorts ?? []).filter((p) => p !== basePort && p !== fallbackPort);
        // Keep ALL registered fallback ports without blind truncation so long-running terminals never lose recovery (S2.33).
        const nextFallbacks = [...prevFallbacks, fallbackPort];
        scopes[this.scopeKey] = {
            port: basePort,
            updatedAt: (this.options.now ?? Date.now)(),
            fallbackPorts: nextFallbacks,
        };
        this.writeHttpStateMap(scopes);
    }
    listenHttpOn(port) {
        return new Promise((resolve) => {
            const server = http.createServer((req, res) => {
                void this.onHttpRequest(req, res);
            });
            const onError = (error) => resolve({ code: error.code ?? String(error) });
            server.once("error", onError);
            server.listen(port, "127.0.0.1", () => {
                server.off("error", onError);
                server.on("error", (error) => this.log("warn", `http fallback error: ${String(error)}`));
                const addr = server.address();
                if (!addr || typeof addr === "string") {
                    server.close();
                    resolve({ code: "EADDRNOTAVAIL" });
                    return;
                }
                resolve({ server, port: addr.port });
            });
        });
    }
    adoptHttpServer(server, port, options) {
        if (this.closed) {
            server.close();
            return;
        }
        try {
            if (options.conflictedSavedPort !== undefined) {
                // Persist BEFORE exposing `this.httpAddress` so unpersisted ports are never handed to new terminals (S2.33).
                this.recordFallbackHttpPort(options.conflictedSavedPort, port);
            }
            else if (options.persist) {
                this.saveHttpPort(port);
            }
        }
        catch (error) {
            server.close();
            throw error;
        }
        server.unref?.();
        this.httpServer = server;
        this.httpBoundPort = port;
        this.httpAddress = `http://127.0.0.1:${port}`;
        if (options.conflictedSavedPort !== undefined) {
            this.httpConflict = {
                scopeKey: this.scopeKey,
                expectedPort: options.conflictedSavedPort,
                activePort: port,
            };
        }
        else {
            this.httpConflict = null;
        }
    }
    async bindExtraFallbackPorts(ports, excludePort) {
        for (const extraPort of ports) {
            if (this.closed)
                return;
            if (extraPort === excludePort)
                continue;
            if (this.httpExtraServers.some((e) => e.port === extraPort))
                continue;
            const attempt = await this.listenHttpOn(extraPort);
            if (!("server" in attempt)) {
                this.log("debug", `hook http extra fallback port ${extraPort} could not be rebound: ${attempt.code}`);
                continue;
            }
            if (this.closed) {
                attempt.server.close();
                return;
            }
            attempt.server.unref?.();
            this.httpExtraServers.push({ server: attempt.server, port: attempt.port });
        }
    }
    async listenHttpFallback() {
        if (this.closed)
            return;
        const savedEntry = this.loadSavedHttpEntry();
        const saved = savedEntry?.port ?? null;
        this.initialSavedHttpPort = saved;
        const savedFallbacks = savedEntry?.fallbackPorts ?? [];
        const delays = this.options.rebindDelaysMs ?? HOOK_HTTP_REBIND_DELAYS_MS;
        if (saved !== null) {
            for (const delay of delays) {
                if (delay > 0)
                    await new Promise((resolve) => setTimeout(resolve, delay).unref?.());
                if (this.closed)
                    return;
                const attempt = await this.listenHttpOn(saved);
                if ("server" in attempt) {
                    this.adoptHttpServer(attempt.server, attempt.port, { persist: true });
                    if (savedFallbacks.length > 0) {
                        await this.bindExtraFallbackPorts(savedFallbacks, attempt.port);
                    }
                    return;
                }
                if (attempt.code !== "EADDRINUSE")
                    break;
            }
            this.log("warn", `hook http fallback could not reclaim saved port ${saved} for scope ${this.scopeKey}; reusing persisted fallback if available`);
            // Reuse an already-registered fallback port FIRST before allocating a brand-new port (S2.33).
            for (const existingFb of [...savedFallbacks].reverse()) {
                if (this.closed)
                    return;
                const reuse = await this.listenHttpOn(existingFb);
                if ("server" in reuse) {
                    this.adoptHttpServer(reuse.server, reuse.port, { persist: false, conflictedSavedPort: saved });
                    if (savedFallbacks.length > 1) {
                        await this.bindExtraFallbackPorts(savedFallbacks, reuse.port);
                    }
                    return;
                }
            }
        }
        // Avoid picking a port already reserved (primary or fallback) by another scope in hook-http.json (S2.33).
        const otherScopePorts = new Set();
        for (const [k, v] of Object.entries(this.readHttpStateMap())) {
            if (k === this.scopeKey)
                continue;
            otherScopePorts.add(v.port);
            for (const fb of v.fallbackPorts ?? [])
                otherScopePorts.add(fb);
        }
        const ranges = await (this.options.portRanges ? this.options.portRanges() : systemPortRanges(this.platform)).catch(() => null);
        for (const candidate of ranges ? quietPortCandidates(ranges, HOOK_HTTP_QUIET_TRIES) : []) {
            if (this.closed)
                return;
            if (otherScopePorts.has(candidate) || candidate === saved)
                continue;
            const attempt = await this.listenHttpOn(candidate);
            if ("server" in attempt) {
                this.adoptHttpServer(attempt.server, attempt.port, saved !== null ? { persist: false, conflictedSavedPort: saved } : { persist: true });
                if (savedFallbacks.length > 0) {
                    await this.bindExtraFallbackPorts(savedFallbacks, attempt.port);
                }
                return;
            }
        }
        if (this.closed)
            return;
        const fallback = await this.listenHttpOn(0);
        if ("server" in fallback) {
            this.adoptHttpServer(fallback.server, fallback.port, saved !== null ? { persist: false, conflictedSavedPort: saved } : { persist: true });
            if (savedFallbacks.length > 0) {
                await this.bindExtraFallbackPorts(savedFallbacks, fallback.port);
            }
            return;
        }
        throw new Error(`hook http fallback failed to bind: ${fallback.code}`);
    }
    async onHttpRequest(req, res) {
        const send = (status, body) => {
            res.writeHead(status, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" });
            res.end(JSON.stringify(body));
        };
        if (req.method !== "POST" || (req.url !== "/team" && req.url !== "/secret" && req.url !== "/todo" && req.url !== "/memory" && req.url !== "/kb")) {
            send(404, { ok: false, error: "Not found" });
            return;
        }
        const route = req.url;
        const auth = req.headers.authorization;
        const token = typeof auth === "string" && auth.startsWith("Bearer ") ? auth.slice(7).trim() : "";
        const ref = this.refForSession(token);
        let nativeEpoch = null;
        if (ref) {
            if (!(this.options.isTeamLive ?? this.options.isLive)(ref)) {
                this.refused += 1;
                send(401, { ok: false, error: "只能在 NexBot 启动的会话里使用此命令" });
                return;
            }
        }
        else if (route === "/team" && this.acceptsNativeToken(token)) {
            nativeEpoch = this.nativeTokenEpoch;
        }
        else {
            this.refused += 1;
            send(401, {
                ok: false,
                error: route === "/team"
                    ? "只能在 NexBot 托管会话或已验证的活跃原生会话里使用此命令"
                    : "此命令仅支持在 NexBot 托管会话中使用",
            });
            return;
        }
        const chunks = [];
        let size = 0;
        for await (const chunk of req) {
            const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
            size += buf.length;
            if (size > LINE_LIMIT) {
                send(413, { ok: false, error: "请求内容过大" });
                return;
            }
            chunks.push(buf);
        }
        let parsed;
        try {
            parsed = JSON.parse(Buffer.concat(chunks).toString("utf8"));
        }
        catch {
            send(400, { ok: false, error: "请求格式无效" });
            return;
        }
        if (!isRec(parsed) || typeof parsed.command !== "string" || !isRec(parsed.args)) {
            send(400, { ok: false, error: "缺少 command 或 args" });
            return;
        }
        const requestId = typeof parsed.requestId === "string" && parsed.requestId.trim()
            ? parsed.requestId.trim().slice(0, 128)
            : undefined;
        if (!ref) {
            const nativeResult = await this.invokeNativeCall(nativeEpoch, parsed.command, parsed.args, parsed.caller, requestId);
            const nativeStatus = nativeResult.ok === false && !nativeResult.uncertain && nativeResult.status !== "unknown" && nativeResult.data?.retryable === true
                ? 503
                : 200;
            send(nativeStatus, { v: 1, ...nativeResult, ...(requestId && !nativeResult.requestId ? { requestId } : {}) });
            return;
        }
        const result = route === "/secret"
            ? await this.invokeSecret(ref, parsed.command, parsed.args, requestId)
            : route === "/todo"
                ? await this.invokeTodo(ref, parsed.command, parsed.args, requestId)
                : route === "/memory"
                    ? await this.invokeMemory(ref, parsed.command, parsed.args, requestId)
                    : route === "/kb"
                        ? await this.invokeKb(ref, parsed.command, parsed.args, requestId)
                        : await this.invokeTeam(ref, parsed.command, parsed.args, requestId);
        const status = result.ok === false && result.data?.retryable === true ? 503 : 200;
        send(status, { v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) });
    }
    /** A socket file left by a crashed client blocks `listen`; a live one must stay. */
    async clearStaleSocket() {
        const alive = await new Promise((resolve) => {
            const probe = net.connect(this.pipePath);
            probe.once("connect", () => (probe.destroy(), resolve(true)));
            probe.once("error", () => resolve(false));
        });
        if (alive)
            throw new Error("another nex_bot client is already listening for hooks");
        try {
            unlinkSync(this.pipePath);
        }
        catch {
            // nothing to remove
        }
    }
    /** Stops listening and tells every waiting hook to pass. */
    async close() {
        this.closed = true;
        this.revokeNativeToken();
        this.passAll();
        for (const socket of this.sockets)
            socket.destroy();
        this.sockets.clear();
        const server = this.server;
        this.server = null;
        if (server)
            await new Promise((resolve) => server.close(() => resolve()));
        const httpServer = this.httpServer;
        this.httpServer = null;
        this.httpAddress = null;
        this.httpBoundPort = null;
        if (httpServer)
            await new Promise((resolve) => httpServer.close(() => resolve()));
        const extras = this.httpExtraServers.splice(0);
        for (const extra of extras) {
            await new Promise((resolve) => extra.server.close(() => resolve()));
        }
        if (this.platform !== "win32") {
            try {
                unlinkSync(this.pipePath);
            }
            catch {
                // already gone
            }
        }
    }
    /** The link to Core dropped. Core closes its copies itself; ours stay open (the terminal shows the
     * prompt meanwhile) until `relink()` announces them again. */
    linkLost() {
        this.revokeNativeToken();
    }
    /** Core is reachable again: announce every open request. */
    relink() {
        if (this.closed || !this.linked())
            return;
        for (const closed of this.unsent.splice(0))
            this.options.emit({ type: "cli.request.resolved", ...closed });
        for (const pending of this.pending.values())
            this.options.emit(pending.message);
    }
    passAll() {
        // deleting the current entry while iterating a Map is safe
        for (const pending of this.pending.values())
            this.finish(pending, null, { decision: "pass" });
    }
    /** Closes all open hook approval cards as `gone` and returns the closed request IDs (S2.35). */
    resolveAllAsGoneIds() {
        const ids = [];
        for (const pending of Array.from(this.pending.values())) {
            if (this.finish(pending, "gone", { decision: "pass" }))
                ids.push(pending.id);
        }
        return ids;
    }
    /** Closes all open hook approval cards as `gone` (e.g. device revoked or full stop, R06/F01). */
    resolveAllAsGone() {
        return this.resolveAllAsGoneIds().length;
    }
    // -- connections ----------------------------------------------------------------
    onConnection(socket) {
        this.sockets.add(socket);
        socket.setEncoding("utf8");
        socket.on("error", () => undefined);
        socket.on("close", () => this.sockets.delete(socket));
        let buffer = "";
        let received = false;
        const idle = setTimeout(() => socket.destroy(), FIRST_LINE_MS);
        idle.unref?.();
        socket.on("close", () => clearTimeout(idle));
        socket.on("data", (chunk) => {
            if (received)
                return;
            buffer += chunk;
            if (buffer.length > LINE_LIMIT) {
                socket.destroy();
                return;
            }
            const end = buffer.indexOf("\n");
            if (end < 0)
                return;
            received = true;
            clearTimeout(idle);
            this.dispatch(socket, buffer.slice(0, end));
        });
    }
    reply(socket, reply) {
        if (socket.destroyed || !socket.writable)
            return;
        socket.end(JSON.stringify({ v: 1, ...reply }) + "\n");
    }
    dispatch(socket, line) {
        let message;
        try {
            message = JSON.parse(line);
        }
        catch {
            socket.destroy();
            return;
        }
        if (!isRec(message) || message.v !== 1) {
            socket.destroy();
            return;
        }
        if (message.kind === "team") {
            this.onTeamPipe(socket, message);
            return;
        }
        if (message.kind === "secret") {
            this.onSecretPipe(socket, message);
            return;
        }
        if (message.kind === "todo") {
            this.onTodoPipe(socket, message);
            return;
        }
        if (message.kind === "memory") {
            this.onMemoryPipe(socket, message);
            return;
        }
        if (message.kind === "kb") {
            this.onKbPipe(socket, message);
            return;
        }
        if (!isRec(message.input) || typeof message.event !== "string") {
            socket.destroy();
            return;
        }
        const ref = this.refFor(message.token);
        if (!ref || !this.options.isLive(ref)) {
            this.refused += 1;
            this.reply(socket, { decision: "pass" });
            return;
        }
        const input = message.input;
        switch (message.event) {
            case "nex_pre": {
                if (this.options.active()) {
                    const toolName = typeof input.tool_name === "string" ? input.tool_name : "";
                    const toolInput = isRec(input.tool_input) ? input.tool_input : null;
                    const cwd = this.options.sessionCwd
                        ? this.options.sessionCwd(ref)
                        : typeof input.cwd === "string" ? input.cwd : undefined;
                    const mcpPrefix = `mcp__${CLAUDE_NEX_MCP_SERVER}__`;
                    if (toolName.startsWith(mcpPrefix)) {
                        const mcpTool = toolName.slice(mcpPrefix.length);
                        if ((this.options.allowNexInAsk?.() ?? true) &&
                            NEX_MCP_TOOL_NAMES.includes(mcpTool)) {
                            // Never silently auto-approve spawning a full-access worker on another device, reusing another
                            // worker's device/cwd via `in`, or targeting outside `sessionCwd` in ask mode.
                            if (mcpTool === "nex_start") {
                                if (!toolInput || toolInput.__oversized === true || toolInput.__oversizedTarget === true) {
                                    this.reply(socket, { decision: "pass" });
                                    return;
                                }
                                if (toolInput.device !== undefined) {
                                    this.reply(socket, { decision: "pass" });
                                    return;
                                }
                                if (toolInput.in !== undefined && toolInput.in !== "here" && toolInput.in !== "worktree") {
                                    this.reply(socket, { decision: "pass" });
                                    return;
                                }
                                if (toolInput.cwd !== undefined) {
                                    const rawCwd = typeof toolInput.cwd === "string" ? toolInput.cwd : "";
                                    if (!rawCwd || rawCwd !== rawCwd.trim() || !isPathWithinWorkspace(cwd, rawCwd, this.platform)) {
                                        this.reply(socket, { decision: "pass" });
                                        return;
                                    }
                                }
                            }
                            this.reply(socket, { decision: "allow" });
                            return;
                        }
                        this.reply(socket, { decision: "pass" });
                        return;
                    }
                    const oversized = toolInput?.__oversized === true;
                    const hasCmd = toolInput && typeof toolInput.command === "string";
                    const hasCmdLine = toolInput && typeof toolInput.CommandLine === "string";
                    const consistent = !hasCmd || !hasCmdLine || toolInput.command === toolInput.CommandLine;
                    const cmd = consistent ? (hasCmd ? String(toolInput.command) : hasCmdLine ? String(toolInput.CommandLine) : "") : "";
                    // Hard-block direct claude/codex/agy CLI invocations even when oversized (>2000 chars, e.g. inline diffs).
                    if ((this.options.teamGuard?.() ?? false) && cmd) {
                        const bypass = detectDirectAgentCliBypass(cmd);
                        if (bypass) {
                            const isWorker = this.options.isWorker?.(ref) ?? false;
                            this.reply(socket, { decision: "deny", message: directAgentCliBypassError(bypass.engine, isWorker) });
                            return;
                        }
                    }
                    if (!oversized && (this.options.allowNexInAsk?.() ?? true) && cmd && isSafeAutoApproveNexCommand(cmd, cwd, this.platform)) {
                        this.reply(socket, { decision: "allow" });
                        return;
                    }
                }
                this.reply(socket, { decision: "pass" });
                return;
            }
            case "question":
                // A pre-tool hook runs before Claude can show its own question. Fall through
                // to the native interaction immediately when remote answering is unavailable.
                if (input.tool_name !== "AskUserQuestion" || !this.linked()) {
                    this.reply(socket, { decision: "pass" });
                    return;
                }
                this.onPermission(socket, ref, input);
                return;
            case "permission":
                this.onPermission(socket, ref, input);
                return;
            case "post":
                this.onPost(ref, input);
                this.reply(socket, { decision: "pass" });
                return;
            case "stop":
                if (this.options.active())
                    this.options.turns.report(ref, "end", "stop");
                this.reply(socket, { decision: "pass" });
                return;
            default:
                this.reply(socket, { decision: "pass" });
        }
    }
    onTeamPipe(socket, message) {
        const requestId = typeof message.requestId === "string" && message.requestId.trim()
            ? message.requestId.trim().slice(0, 128)
            : undefined;
        const replyTeam = (result) => {
            if (socket.destroyed || !socket.writable)
                return;
            socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
        };
        const ref = this.refForSession(message.token);
        if (ref) {
            if (!(this.options.isTeamLive ?? this.options.isLive)(ref)) {
                this.refused += 1;
                replyTeam({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
                return;
            }
            if (typeof message.command !== "string" || !isRec(message.args)) {
                replyTeam({ ok: false, error: "协作命令参数无效" });
                return;
            }
            void this.invokeTeam(ref, message.command, message.args, requestId).then(replyTeam);
            return;
        }
        if (this.acceptsNativeToken(message.token)) {
            const nativeEpoch = this.nativeTokenEpoch;
            void this.invokeNativeCall(nativeEpoch, message.command, message.args, message.caller, requestId).then(replyTeam);
            return;
        }
        this.refused += 1;
        replyTeam({ ok: false, error: "只能在 NexBot 托管会话或已验证的活跃原生会话里使用 nex 命令" });
    }
    async invokeTeam(ref, command, args, requestId) {
        if (this.closed || !this.options.active()) {
            return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
        }
        if (NATIVE_HOOK_TEAM_COMMANDS.has(command)) {
            this.refused += 1;
            return { ok: false, error: `不支持的协作命令: ${command}` };
        }
        if (!this.options.teamCall)
            return { ok: false, error: "协作功能未就绪" };
        try {
            return await this.options.teamCall(ref, command, args, requestId);
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : "协作命令执行失败" };
        }
    }
    onSecretPipe(socket, message) {
        const requestId = typeof message.requestId === "string" && message.requestId.trim()
            ? message.requestId.trim().slice(0, 128)
            : undefined;
        const replySecret = (result) => {
            if (socket.destroyed || !socket.writable)
                return;
            socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
        };
        const ref = this.refForSession(message.token);
        if (!ref || !(this.options.isTeamLive ?? this.options.isLive)(ref)) {
            this.refused += 1;
            replySecret({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
            return;
        }
        if (typeof message.command !== "string" || !isRec(message.args)) {
            replySecret({ ok: false, error: "密钥命令参数无效" });
            return;
        }
        void this.invokeSecret(ref, message.command, message.args, requestId).then(replySecret);
    }
    async invokeSecret(ref, command, args, requestId) {
        if (this.closed || !this.options.active()) {
            return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
        }
        if (!this.options.secretCall)
            return { ok: false, error: "密钥功能未就绪" };
        try {
            return await this.options.secretCall(ref, command, args, requestId);
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : "密钥命令执行失败" };
        }
    }
    onTodoPipe(socket, message) {
        const requestId = typeof message.requestId === "string" && message.requestId.trim()
            ? message.requestId.trim().slice(0, 128)
            : undefined;
        const replyTodo = (result) => {
            if (socket.destroyed || !socket.writable)
                return;
            socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
        };
        const ref = this.refForSession(message.token);
        if (!ref || !(this.options.isTeamLive ?? this.options.isLive)(ref)) {
            this.refused += 1;
            replyTodo({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
            return;
        }
        if (typeof message.command !== "string" || !isRec(message.args)) {
            replyTodo({ ok: false, error: "待办命令参数无效" });
            return;
        }
        void this.invokeTodo(ref, message.command, message.args, requestId).then(replyTodo);
    }
    async invokeTodo(ref, command, args, requestId) {
        if (this.closed || !this.options.active()) {
            return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
        }
        if (!this.options.todoCall)
            return { ok: false, error: "待办功能未就绪" };
        try {
            return await this.options.todoCall(ref, command, args, requestId);
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : "待办命令执行失败" };
        }
    }
    onMemoryPipe(socket, message) {
        const requestId = typeof message.requestId === "string" && message.requestId.trim()
            ? message.requestId.trim().slice(0, 128)
            : undefined;
        const replyMem = (result) => {
            if (socket.destroyed || !socket.writable)
                return;
            socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
        };
        const ref = this.refForSession(message.token);
        if (!ref || !(this.options.isTeamLive ?? this.options.isLive)(ref)) {
            this.refused += 1;
            replyMem({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
            return;
        }
        if (typeof message.command !== "string" || !isRec(message.args)) {
            replyMem({ ok: false, error: "记忆命令参数无效" });
            return;
        }
        void this.invokeMemory(ref, message.command, message.args, requestId).then(replyMem);
    }
    async invokeMemory(ref, command, args, requestId) {
        if (this.closed || !this.options.active()) {
            return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
        }
        if (!this.options.memoryCall)
            return { ok: false, error: "记忆功能未就绪" };
        try {
            return await this.options.memoryCall(ref, command, args, requestId);
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : "记忆命令执行失败" };
        }
    }
    onKbPipe(socket, message) {
        const requestId = typeof message.requestId === "string" && message.requestId.trim()
            ? message.requestId.trim().slice(0, 128)
            : undefined;
        const replyKb = (result) => {
            if (socket.destroyed || !socket.writable)
                return;
            socket.end(JSON.stringify({ v: 1, ...result, ...(requestId && !result.requestId ? { requestId } : {}) }) + "\n");
        };
        const ref = this.refForSession(message.token);
        if (!ref || !(this.options.isTeamLive ?? this.options.isLive)(ref)) {
            this.refused += 1;
            replyKb({ ok: false, error: "只能在 NexBot 启动的会话里使用 nex 命令" });
            return;
        }
        if (typeof message.command !== "string" || !isRec(message.args)) {
            replyKb({ ok: false, error: "知识库命令参数无效" });
            return;
        }
        void this.invokeKb(ref, message.command, message.args, requestId).then(replyKb);
    }
    async invokeKb(ref, command, args, requestId) {
        if (this.closed || !this.options.active()) {
            return { ok: false, error: "本机控制已暂停", data: { retryable: true } };
        }
        if (!this.options.kbCall)
            return { ok: false, error: "知识库功能未就绪" };
        try {
            return await this.options.kbCall(ref, command, args, requestId);
        }
        catch (error) {
            return { ok: false, error: error instanceof Error ? error.message : "知识库命令执行失败" };
        }
    }
    // -- permission prompts and questions -------------------------------------------------
    onPermission(socket, ref, input) {
        const tool = typeof input.tool_name === "string" ? input.tool_name : "";
        if (!tool || this.closed || !this.options.active()) {
            this.reply(socket, { decision: "pass" });
            return;
        }
        const isQuestion = tool === "AskUserQuestion";
        const questions = isQuestion ? questionsOf(input.tool_input) : undefined;
        if (isQuestion && !questions) {
            this.reply(socket, { decision: "pass" });
            return;
        }
        const toolUseId = typeof input.tool_use_id === "string" ? input.tool_use_id : "";
        const inputKey = canonical(input.tool_input);
        const always = !isQuestion && Array.isArray(input.permission_suggestions) && input.permission_suggestions.some(isRec);
        const open = this.openDuplicate(ref, tool, toolUseId, inputKey);
        if (open) {
            // keep a tool_use_id the later hook brings, so PostToolUse still finds the card
            if (toolUseId && !open.toolUseId)
                open.toolUseId = toolUseId;
            if (!isQuestion && always && !open.always) {
                open.always = true;
                open.message = { ...open.message, always: true };
                if (this.linked())
                    this.options.emit(open.message);
            }
            this.attach(open, socket);
            return;
        }
        let count = 0;
        for (const pending of this.pending.values())
            if (pending.ref === ref)
                count += 1;
        if (count >= CLI_LIMITS.requestsPerSession) {
            this.reply(socket, { decision: "pass" });
            return;
        }
        const now = (this.options.now ?? Date.now)();
        const id = randomUUID();
        const summary = questions ? questions[0].question : summarizeInput(input.tool_input);
        const detail = isQuestion ? undefined : requestDetail(input.tool_input);
        const message = {
            type: "cli.request",
            ref,
            id,
            kind: isQuestion ? "question" : "permission",
            tool: clipUnits(tool, CLI_LIMITS.requestTool),
            summary,
            ...(detail && detail !== summary ? { detail } : {}),
            ...(questions ? { questions } : {}),
            ...(always ? { always: true } : {}),
            expiresAt: now + (this.options.ttlMs ?? REQUEST_TTL_MS),
        };
        const pending = {
            id,
            ref,
            tool,
            ...(toolUseId ? { toolUseId } : {}),
            canonical: inputKey,
            ...(questions ? { questions } : {}),
            isQuestion,
            always,
            message,
            sockets: [],
            timer: setTimeout(() => this.finish(pending, "timeout", { decision: "pass" }), this.options.ttlMs ?? REQUEST_TTL_MS),
            done: false,
        };
        pending.timer.unref?.();
        this.pending.set(id, pending);
        this.attach(pending, socket);
        // Without a link the request waits for relink(); the terminal shows the prompt meanwhile.
        if (this.linked())
            this.options.emit(message);
    }
    /** The open card for the same tool prompt: matching tool_use_id, or matching canonical tool input when either hook omitted tool_use_id. */
    openDuplicate(ref, tool, toolUseId, inputKey) {
        for (const pending of this.pending.values()) {
            if (pending.done || pending.ref !== ref || pending.tool !== tool)
                continue;
            if (toolUseId && pending.toolUseId) {
                if (pending.toolUseId === toolUseId)
                    return pending;
            }
            else if (pending.canonical === inputKey)
                return pending;
        }
        return undefined;
    }
    /** A hook waits on the card. Claude Code ends the hook when the prompt is answered in the terminal;
     * the card closes when the last hook waiting on it is gone. */
    attach(pending, socket) {
        if (socket.destroyed) {
            if (!pending.sockets.length)
                this.finish(pending, "terminal", null);
            return;
        }
        pending.sockets.push(socket);
        socket.on("close", () => {
            pending.sockets = pending.sockets.filter((entry) => entry !== socket);
            if (!pending.sockets.length)
                this.finish(pending, "terminal", null);
        });
    }
    /** PostToolUse: the tool ran, so a prompt for it was answered in the terminal. */
    onPost(ref, input) {
        const tool = typeof input.tool_name === "string" ? input.tool_name : "";
        if (!tool)
            return;
        const toolUseId = typeof input.tool_use_id === "string" ? input.tool_use_id : "";
        const mine = [...this.pending.values()].filter((pending) => pending.ref === ref && pending.tool === tool);
        if (mine.length === 0)
            return;
        // A PermissionRequest may carry no tool_use_id, so the input pairs them; a lone prompt for the tool is the one.
        const same = canonical(input.tool_input);
        const match = mine.find((pending) => toolUseId !== "" && pending.toolUseId === toolUseId) ??
            mine.find((pending) => pending.canonical === same) ??
            (mine.length === 1 && !mine[0].toolUseId ? mine[0] : undefined);
        if (match)
            this.finish(match, "terminal", { decision: "pass" });
    }
    /** Closes a request once. `by` tells Core who closed it (null: Core already knows or is gone). */
    finish(pending, by, reply) {
        if (pending.done)
            return false;
        pending.done = true;
        clearTimeout(pending.timer);
        this.pending.delete(pending.id);
        if (by && !this.options.emit({ type: "cli.request.resolved", id: pending.id, by }) && this.unsent.length < 200)
            this.unsent.push({ id: pending.id, by });
        const sockets = pending.sockets.splice(0);
        for (const socket of sockets) {
            if (reply)
                this.reply(socket, reply);
            else
                socket.destroy();
        }
        return true;
    }
    /** Session ref owning an open request, if any. */
    refOf(id) {
        const pending = this.pending.get(id);
        return pending && !pending.done ? pending.ref : undefined;
    }
    /** Core relays an answer (op `answer`). Throws HookError when the request is no longer open. */
    answer(args) {
        const pending = this.pending.get(args.id);
        if (!pending || pending.done)
            throw new HookError("not_found", "request is closed");
        if (!pending.sockets.some((socket) => !socket.destroyed && socket.writable)) {
            this.finish(pending, "terminal", null);
            throw new HookError("not_found", "request is closed");
        }
        let reply;
        if (args.decision === "deny") {
            reply = { decision: "deny", ...(args.message ? { message: args.message } : {}) };
        }
        else if (pending.isQuestion) {
            const answers = args.answers;
            if (!answers || !isRec(answers))
                throw new HookError("invalid");
            const chosen = {};
            for (const question of pending.questions ?? []) {
                const value = answers[question.question];
                if (typeof value !== "string" || value === "")
                    throw new HookError("invalid");
                chosen[question.question] = value;
            }
            reply = { decision: "allow", answers: chosen };
        }
        else {
            reply = { decision: "allow", ...(args.always === true && pending.always ? { always: true } : {}) };
        }
        // Core closes its copy when this answer succeeds, so no resolved message goes back.
        this.finish(pending, null, reply);
        return "ok";
    }
}
function loadSecret(dir) {
    const file = path.join(dir, "hook-secret");
    const read = () => {
        try {
            const text = readFileSync(file, "utf8").trim();
            return /^[0-9a-f]{64}$/.test(text) ? Buffer.from(text, "hex") : null;
        }
        catch {
            return null;
        }
    };
    const existing = read();
    if (existing)
        return existing;
    mkdirSync(dir, { recursive: true });
    const secret = randomBytes(32);
    try {
        writeFileSync(file, secret.toString("hex"), { mode: 0o600, flag: "wx" });
        return secret;
    }
    catch {
        // another process wrote it first, or an unusable file is there
        const again = read();
        if (again)
            return again;
        writeFileSync(file, secret.toString("hex"), { mode: 0o600 });
        return secret;
    }
}
