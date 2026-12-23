// Joining the Codex shared app-server daemon as a second client. When a Codex TUI
// runs against the shared daemon (its control socket lives in
// `<CODEX_HOME>/app-server-control/`), `codex app-server proxy` bridges stdio to that
// socket, and the JSON-RPC conversation below lets nex_bot see which threads are
// loaded, start or steer a turn in one, and answer its approval prompts.
//
// Nothing here starts, stops or configures the daemon: when there is no control
// socket (or the proxy cannot connect) the home simply has no daemon, and sessions
// keep to their other routes. Closing a connection only ends the proxy process.
//
// Wire notes (generated schema, codex app-server): messages omit the "jsonrpc"
// field; the handshake is `initialize` then an `initialized` notification.
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { readdir } from "node:fs/promises";
import { setTimeout as delay } from "node:timers/promises";
import { emptyCodexTitle, isNexAgentCodexTitle } from "./codex-title.ts";
import path from "node:path";
import { CLI_LIMITS, SKILL_LIMIT, normalizeCliSuggestion, skillCommandName, cliRef, isCliNativeId } from "../../../shared/cli-agents.ts";
import { clipUnits } from "./items.ts";
import { revisedUserText } from "./regeneration.ts";
import { stripLocalCliMediaHints } from "../../../shared/cli-images.ts";
import { parseCodexAsyncQuestions } from "./codex-questions.ts";
import { CODEX_INPUT_HINTS } from "../codex-delivery.ts";
import { windowsCodexShellPath } from "./windows-path.ts";
const CONTROL_DIR = "app-server-control";
const RPC_TIMEOUT_MS = 15_000;
const LIST_PAGE = 200;
const LIST_MAX = 1000;
const RETRY_MS = 15_000;
const LIST_EVERY_MS = 1500;
const REQUEST_TTL_MS = 1_790_000;
const LINE_MAX = 8 * 1024 * 1024;
const FORK_LINE_MAX = 128 * 1024 * 1024;
export class DaemonError extends Error {
    code;
    constructor(code, message) {
        super(message);
        this.code = code;
        this.name = "DaemonError";
    }
}
function rec(value) {
    return value && typeof value === "object" && !Array.isArray(value) ? value : null;
}
function str(value) {
    return typeof value === "string" && value !== "" ? value : undefined;
}
class Rpc {
    peer;
    handler;
    nextId = 1;
    waiting = new Map();
    ended = false;
    constructor(peer, handler) {
        this.peer = peer;
        this.handler = handler;
        peer.onLine((line) => this.line(line));
        peer.onClose(() => this.end());
    }
    get open() {
        return !this.ended;
    }
    request(method, params, ms = RPC_TIMEOUT_MS) {
        if (this.ended)
            return Promise.reject(new DaemonError("stopped", "会话已停止"));
        const id = this.nextId++;
        return new Promise((resolve, reject) => {
            const timer = setTimeout(() => {
                this.waiting.delete(id);
                reject(new DaemonError("unknown", "会话没有响应"));
            }, ms);
            timer.unref?.();
            this.waiting.set(id, { method, resolve: resolve, reject, timer });
            if (!this.peer.send(JSON.stringify({ id, method, params }))) {
                clearTimeout(timer);
                this.waiting.delete(id);
                reject(new DaemonError("stopped", "会话已停止"));
            }
        });
    }
    notify(method, params) {
        this.peer.send(JSON.stringify(params ? { method, params } : { method }));
    }
    respond(id, result) {
        return this.peer.send(JSON.stringify({ id, result }));
    }
    close() {
        this.end();
        try {
            this.peer.close();
        }
        catch {
            // already gone
        }
    }
    end() {
        if (this.ended)
            return;
        this.ended = true;
        for (const [id, entry] of this.waiting) {
            clearTimeout(entry.timer);
            const submitted = entry.method === "turn/steer" || entry.method === "turn/start" || entry.method === "thread/compact/start";
            entry.reject(submitted ? new DaemonError("unknown", "消息的投递结果待确认") : new DaemonError("stopped", "会话已停止"));
            this.waiting.delete(id);
        }
        this.handler.closed();
    }
    line(line) {
        const trimmed = line.trim();
        if (!trimmed.startsWith("{"))
            return;
        let message;
        try {
            message = rec(JSON.parse(trimmed));
        }
        catch {
            return;
        }
        if (!message)
            return;
        const method = typeof message.method === "string" ? message.method : undefined;
        const id = typeof message.id === "number" || typeof message.id === "string" ? message.id : undefined;
        if (method !== undefined) {
            const params = rec(message.params) ?? {};
            if (id !== undefined)
                this.handler.request(id, method, params);
            else
                this.handler.notification(method, params);
            return;
        }
        if (typeof id !== "number")
            return;
        const entry = this.waiting.get(id);
        if (!entry)
            return;
        this.waiting.delete(id);
        clearTimeout(entry.timer);
        const failure = rec(message.error);
        if (!failure) {
            if (entry.method === "turn/interrupt" && !rec(message.result))
                entry.reject(new DaemonError("unknown", "未收到 Codex 中断回执"));
            else
                entry.resolve(message.result ?? {});
            return;
        }
        const detail = str(failure.message) ?? "request failed";
        if (entry.method === "thread/compact/start" && failure.code === -32601) {
            entry.reject(new DaemonError("read_only", "Codex 不支持原生压缩"));
            return;
        }
        // Only an explicit rejection is safe to convert to a second submission.
        const ended = entry.method === "turn/steer" && /^no active turn to steer\b/i.test(detail);
        const replaced = entry.method === "turn/steer" && /^expected active turn id .* but found /i.test(detail);
        const code = replaced ? "busy" : ended ? "turn_changed" : "unknown";
        entry.reject(new DaemonError(code, clipUnits(`Codex: ${detail}`, 200)));
    }
}
// ---------------------------------------------------------------------------
// the real connection: `codex app-server proxy`
const CMD_SCRIPT = /\.(cmd|bat)$/i;
const CMD_UNSAFE = /[&|<>^%"!\r\n]/;
/** `child.kill()` on a cmd.exe wrapper ends only cmd.exe; the Codex under it would keep running. */
function taskkillTree(pid) {
    try {
        const killer = spawn("taskkill.exe", ["/PID", String(pid), "/T", "/F"], { windowsHide: true, stdio: "ignore" });
        killer.once("error", () => { });
        killer.unref();
    }
    catch {
        // the child may already be gone
    }
}
/** A peer that speaks to the daemon through `codex app-server proxy`, with CODEX_HOME set to `home`. */
export function proxyConnector(options) {
    return (home) => connectCodexProcess(options, home, "proxy");
}
async function connectCodexProcess(options, home, mode, cwd, lineMax = LINE_MAX) {
    const file = await options.codexPath();
    if (!file)
        throw new DaemonError("cli_missing", "未找到 Codex");
    const platform = options.platform ?? process.platform;
    const env = { ...(options.env ?? process.env) };
    if (platform === "win32") {
        for (const key of Object.keys(env))
            if (key.toUpperCase() === "CODEX_HOME")
                delete env[key];
        Object.assign(env, await windowsCodexShellPath(env));
    }
    env.CODEX_HOME = home;
    let command = file;
    const subcommand = mode === "proxy" ? "proxy" : "--stdio";
    let args = ["app-server", subcommand];
    let verbatim = false;
    if (platform === "win32" && CMD_SCRIPT.test(file)) {
        if (CMD_UNSAFE.test(file))
            throw new DaemonError("cli_missing", "Codex 路径不可用");
        command = env.ComSpec ?? env.COMSPEC ?? "cmd.exe";
        args = ["/d", "/s", "/c", `""${file}" app-server ${subcommand}"`];
        verbatim = true;
    }
    const child = (options.spawnFn ?? spawn)(command, args, { cwd, env, stdio: ["pipe", "pipe", "pipe"], windowsHide: true, windowsVerbatimArguments: verbatim });
    const stop = () => {
        if (verbatim && child.pid && child.exitCode === null)
            (options.killTreeFn ?? taskkillTree)(child.pid);
        else
            child.kill();
    };
    return new Promise((resolve, reject) => {
        const lines = [];
        const closers = [];
        let buffer = "";
        let done = false;
        const closed = () => {
            if (done)
                return;
            done = true;
            for (const listener of closers)
                listener();
        };
        child.once("error", (error) => {
            if (!done)
                reject(new DaemonError("stopped", clipUnits(String(error.message), 200)));
            closed();
        });
        child.once("close", closed);
        child.stdin?.on("error", () => { });
        child.stderr?.on("data", () => { });
        child.stdout?.setEncoding("utf8");
        child.stdout?.on("data", (chunk) => {
            const start = buffer.length;
            buffer += chunk;
            let at = buffer.indexOf("\n", start);
            while (at >= 0) {
                const line = buffer.slice(0, at);
                buffer = buffer.slice(at + 1);
                for (const listener of lines)
                    listener(line);
                at = buffer.indexOf("\n");
            }
            if (buffer.length > lineMax)
                stop();
        });
        child.once("spawn", () => resolve({
            send: (line) => {
                if (done || !child.stdin || child.stdin.destroyed)
                    return false;
                child.stdin.write(line + "\n");
                return true;
            },
            close: () => {
                if (mode === "proxy")
                    stop();
                else {
                    child.stdin?.end();
                    const kill = setTimeout(stop, 1500);
                    kill.unref();
                    child.once("close", () => clearTimeout(kill));
                }
            },
            onLine: (listener) => void lines.push(listener),
            onClose: (listener) => {
                if (done)
                    listener();
                else
                    closers.push(listener);
            },
        }));
    });
}
/** Give a new CLI chat a durable ID before the terminal waits for its first message. */
export async function prepareCodexThread(input, options = {}) {
    const peer = await connectCodexProcess({ ...options, codexPath: async () => input.executable }, input.home, "stdio", input.cwd);
    const rpc = new Rpc(peer, { notification() { }, request() { }, closed() { } });
    const closed = new Promise((resolve) => peer.onClose(resolve));
    try {
        const timeout = 6_000;
        await rpc.request("initialize", { clientInfo: { name: "nexbot", title: "NexBot", version: "1" }, capabilities: null }, timeout);
        rpc.notify("initialized");
        const result = await rpc.request("thread/start", { cwd: input.cwd }, timeout);
        const id = rec(result.thread)?.id;
        if (!isCliNativeId(id))
            throw new DaemonError("unknown", "Codex 没有返回会话 ID");
        // Codex lazily creates the rollout. Naming the blank thread persists it without submitting a turn.
        await rpc.request("thread/name/set", { threadId: id, name: emptyCodexTitle(id) }, timeout);
        return id;
    }
    finally {
        rpc.close();
        await closed;
    }
}
/** Fork `parentId` natively through the app server and persist the copy at once, so the terminal resumes a known
 * thread. `codex fork` in a terminal writes no rollout until the first message: the new thread had no ID to report,
 * and Core kept a provisional session the branch could never leave. */
export async function forkCodexThread(input, options = {}) {
    // `thread/fork` returns the forked thread's turns in one JSON-RPC line, which can exceed 8 MiB on long threads.
    const peer = await connectCodexProcess({ ...options, codexPath: async () => input.executable }, input.home, "stdio", input.cwd, FORK_LINE_MAX);
    const rpc = new Rpc(peer, { notification() { }, request() { }, closed() { } });
    const closed = new Promise((resolve) => peer.onClose(resolve));
    try {
        await rpc.request("initialize", { clientInfo: { name: "nexbot", title: "NexBot", version: "1" }, capabilities: null }, 6_000);
        rpc.notify("initialized");
        const result = await rpc.request("thread/fork", {
            threadId: input.parentId, cwd: input.cwd, ...(input.lastTurnId ? { lastTurnId: input.lastTurnId } : {}),
        }, 30_000);
        const thread = rec(result.thread);
        const id = thread?.id;
        if (!isCliNativeId(id) || id === input.parentId)
            throw new DaemonError("unknown", "Codex 没有返回分叉会话 ID");
        // a Codex that ignores `lastTurnId` hands back the whole thread: say so rather than branch from the wrong place
        const rawTurns = thread?.turns;
        const turns = Array.isArray(rawTurns) ? rawTurns : [];
        if (input.lastTurnId && turns.length && rec(turns.at(-1))?.id !== input.lastTurnId) {
            // the copy it made anyway is nobody's: drop it
            await rpc.request("thread/delete", { threadId: id }, 6_000).catch(() => undefined);
            throw new DaemonError("invalid", "这台电脑的 Codex 版本不支持从指定回复分支，升级 Codex 后再试");
        }
        // like a new thread: naming it persists the rollout before any turn, but never fail after the fork already exists
        await rpc.request("thread/name/set", { threadId: id, name: emptyCodexTitle(id) }, 6_000).catch(() => undefined);
        return id;
    }
    finally {
        rpc.close();
        await closed;
    }
}
/** Inspect the durable queue without resuming the thread or becoming its writer. */
export async function codexQueueEmpty(options, home, cwd, threadId) {
    const peer = await connectCodexProcess(options, home, "stdio", cwd);
    const rpc = new Rpc(peer, { notification() { }, request() { }, closed() { } });
    try {
        await rpc.request("initialize", { clientInfo: { name: "nexbot", version: "1" }, capabilities: { experimentalApi: true } }, 4000);
        rpc.notify("initialized");
        const page = await rpc.request("thread/queue/list", { threadId, limit: 1 }, 4000);
        if (!Array.isArray(page.data))
            throw new DaemonError("unknown", "Codex 未返回队列记录");
        return page.data.length === 0 && page.nextCursor == null;
    }
    finally {
        rpc.close();
    }
}
/** Ask the installed CLI for its enabled project, user and plugin skills without starting a turn. */
export async function codexSkills(options, home, cwd) {
    const peer = await connectCodexProcess(options, home, "stdio", cwd);
    const rpc = new Rpc(peer, { notification() { }, request() { }, closed() { } });
    try {
        await rpc.request("initialize", { clientInfo: { name: "nexbot", version: "1" }, capabilities: null }, 4000);
        rpc.notify("initialized");
        const result = await rpc.request("skills/list", { cwds: [cwd] }, 8000);
        const group = Array.isArray(result.data) ? rec(result.data[0]) : null;
        if (!Array.isArray(group?.skills))
            throw new DaemonError("invalid", "Codex 未返回技能列表");
        const unique = new Map();
        for (const entry of group.skills) {
            const row = rec(entry);
            if (!row || row.enabled === false || typeof row.name !== "string" || !skillCommandName.test(row.name) || unique.has(row.name))
                continue;
            unique.set(row.name, { name: row.name, description: clipUnits(str(row.shortDescription) ?? str(row.description) ?? "", 300) });
            if (unique.size === SKILL_LIMIT)
                break;
        }
        return { skills: [...unique.values()] };
    }
    finally {
        rpc.close();
    }
}
/** Rename only our own placeholder using the native API, without loading a turn. */
export async function updateCodexThreadNames(options, home, names, active) {
    if (!active())
        return;
    const peer = await connectCodexProcess(options, home, "stdio");
    const rpc = new Rpc(peer, { notification() { }, request() { }, closed() { } });
    try {
        await rpc.request("initialize", { clientInfo: { name: "nexbot", version: "1" }, capabilities: null }, 4000);
        rpc.notify("initialized");
        await Promise.allSettled([...names].map(async ([threadId, name]) => {
            const reply = await rpc.request("thread/read", { threadId, includeTurns: false }, 4000);
            const thread = rec(reply.thread);
            if (active() && thread?.id === threadId && thread.originator === "nexbot" && isNexAgentCodexTitle(threadId, thread.name) && thread.name !== name) {
                await rpc.request("thread/name/set", { threadId, name }, 4000);
            }
        }));
    }
    finally {
        rpc.close();
    }
}
/** Natively archives, unarchives or permanently deletes a Codex thread via `codex app-server`. */
export async function manageCodexThread(options, home, action, threadId) {
    const peer = await connectCodexProcess(options, home, "stdio");
    const rpc = new Rpc(peer, { notification() { }, request() { }, closed() { } });
    const closed = new Promise((resolve) => peer.onClose(resolve));
    const method = action === "archive" ? "thread/archive" : action === "unarchive" ? "thread/unarchive" : "thread/delete";
    try {
        await rpc.request("initialize", { clientInfo: { name: "nexbot", title: "NexBot", version: "1" }, capabilities: null }, 6000);
        rpc.notify("initialized");
        await rpc.request(method, { threadId }, 12_000);
    }
    finally {
        rpc.close();
        await closed;
    }
}
/** True when `<home>/app-server-control/` holds anything: a control socket a TUI may be using. */
export async function controlSocketExists(home) {
    try {
        return (await readdir(path.join(home, CONTROL_DIR))).length > 0;
    }
    catch {
        return false;
    }
}
/** Do not discard guidance, attachments or a partial/summary view of the input. */
function matchesPrompt(turn, expected) {
    if (turn.itemsView !== undefined && turn.itemsView !== "full")
        return false;
    if (!Array.isArray(turn.items) || !turn.items.every(item => str(rec(item)?.type)))
        return false;
    const messages = turn.items.filter(item => item.type === "userMessage");
    const content = messages.length === 1 ? messages[0].content : undefined;
    const part = Array.isArray(content) && content.length === 1 ? rec(content[0]) : null;
    return part?.type === "text" && typeof part.text === "string" && stripLocalCliMediaHints(revisedUserText(part.text)) === expected;
}
/** `request_user_input` (Codex's blocking question tool, plan mode) asks through this server request. */
const QUESTION_METHOD = "item/tool/requestUserInput";
const MAX_QUESTION_ID = 200;
const APPROVALS = {
    "item/commandExecution/requestApproval": "shell",
    "item/fileChange/requestApproval": "apply_patch",
    "item/permissions/requestApproval": "permissions",
};
export class CodexDaemons {
    options;
    homes = new Map();
    requests = new Map();
    closed = false;
    constructor(options) {
        this.options = options;
    }
    now() {
        return (this.options.now ?? Date.now)();
    }
    log(level, message) {
        try {
            this.options.log?.(level, message);
        }
        catch {
            // logging must not break the client
        }
    }
    home(home) {
        let state = this.homes.get(home);
        if (!state) {
            state = { rpc: null, connecting: null, threads: undefined, listedAt: Number.NEGATIVE_INFINITY, retryAt: 0, joined: new Set(), active: new Map(), submissions: new Map() };
            this.homes.set(home, state);
        }
        return state;
    }
    /** The threads the daemon had loaded at the last refresh; undefined without a daemon. */
    threads(home) {
        const state = this.homes.get(home);
        return state?.rpc?.open ? state.threads : undefined;
    }
    /** Drops local daemon tracking for a thread that was archived or deleted. */
    forgetThread(home, threadId) {
        const state = this.homes.get(home);
        if (!state)
            return;
        state.joined.delete(threadId);
        state.active.delete(threadId);
        state.threads?.delete(threadId);
        for (const request of this.requests.values()) {
            if (request.home === home && request.threadId === threadId)
                this.resolve(request, "gone");
        }
        const submission = state.submissions.get(threadId);
        if (submission)
            submission.changed = true;
    }
    async listLoaded(rpc, wanted) {
        const found = new Set();
        let cursor = null;
        do {
            const page = await rpc.request("thread/loaded/list", { limit: LIST_PAGE, ...(cursor ? { cursor } : {}) }, this.options.rpcTimeoutMs);
            const data = Array.isArray(page.data) ? page.data : [];
            for (const id of data)
                if (isCliNativeId(id))
                    found.add(id);
            if (wanted && found.has(wanted))
                break;
            cursor = str(page.nextCursor) ?? null;
        } while (cursor && found.size < LIST_MAX);
        return found;
    }
    /** Looks at the daemon again (at most every `listEveryMs`). Never throws and never starts a daemon. */
    async refresh(home) {
        if (this.closed)
            return;
        const state = this.home(home);
        const detect = this.options.detect ?? controlSocketExists;
        if (!(await detect(home))) {
            if (state.rpc)
                state.rpc.close();
            return;
        }
        const rpc = await this.connection(home, state);
        if (!rpc)
            return;
        if (this.now() - state.listedAt < (this.options.listEveryMs ?? LIST_EVERY_MS))
            return;
        try {
            const found = await this.listLoaded(rpc);
            if (state.rpc !== rpc || !rpc.open)
                return;
            state.threads = found;
            state.listedAt = this.now();
        }
        catch (error) {
            this.log("warn", `listing the daemon's threads failed: ${String(error)}`);
            rpc.close();
        }
    }
    connection(home, state) {
        if (state.rpc?.open)
            return Promise.resolve(state.rpc);
        if (state.connecting)
            return state.connecting;
        if (this.now() < state.retryAt)
            return Promise.resolve(null);
        state.connecting = (async () => {
            let rpc = null;
            const openRpc = (peer) => {
                const conn = new Rpc(peer, {
                    notification: (method, params) => this.onNotification(home, method, params),
                    request: (id, method, params) => this.onRequest(home, conn, id, method, params),
                    closed: () => this.onClosed(home, conn),
                });
                return conn;
            };
            try {
                const peer = await this.options.connect(home);
                rpc = openRpc(peer);
                const clientInfo = { name: "nexbot", title: "NexBot", version: "1" };
                const initWith = async (conn, capabilities) => {
                    await conn.request("initialize", { clientInfo, capabilities }, this.options.rpcTimeoutMs);
                };
                try {
                    await initWith(rpc, { experimentalApi: true });
                }
                catch (error) {
                    const timedOut = error instanceof DaemonError && error.message === "会话没有响应";
                    if (timedOut || this.closed)
                        throw error;
                    // Older Codex daemons may reject `experimentalApi` and asynchronously drop the peer;
                    // close the rejected connection and fall back once on a fresh connection with `capabilities: null`.
                    const rejected = rpc;
                    rpc = null;
                    rejected.close();
                    if (this.closed)
                        throw error;
                    const fallbackPeer = await this.options.connect(home);
                    rpc = openRpc(fallbackPeer);
                    await initWith(rpc, null);
                }
                rpc.notify("initialized");
                if (this.closed) {
                    rpc.close();
                    return null;
                }
                state.rpc = rpc;
                state.retryAt = 0;
                state.threads = undefined;
                state.listedAt = Number.NEGATIVE_INFINITY;
                return rpc;
            }
            catch (error) {
                this.log("debug", `no usable Codex daemon for ${home}: ${String(error)}`);
                state.retryAt = this.now() + (this.options.retryMs ?? RETRY_MS);
                rpc?.close();
                return null;
            }
            finally {
                state.connecting = null;
            }
        })();
        return state.connecting;
    }
    onClosed(home, rpc) {
        const state = this.homes.get(home);
        if (!state || (rpc && state.rpc && state.rpc !== rpc))
            return;
        const had = state.rpc !== null;
        state.rpc = null;
        state.threads = undefined;
        state.joined.clear();
        state.active.clear();
        state.retryAt = this.now() + (this.options.retryMs ?? RETRY_MS);
        for (const tracked of this.requests.values())
            if (tracked.home === home)
                this.resolve(tracked, "gone");
        if (had)
            this.options.onLost?.(home);
    }
    // -- joining and sending ---------------------------------------------------------
    async ready(home) {
        const state = this.home(home);
        const rpc = await this.connection(home, state);
        if (!rpc)
            throw new DaemonError("stopped", "会话已停止");
        return { state, rpc };
    }
    /** Joins a loaded thread as a second client (without its history) and learns whether a turn is running. */
    async join(home, threadId) {
        const { state, rpc } = await this.ready(home);
        if (state.joined.has(threadId))
            return;
        await rpc.request("thread/resume", { threadId, excludeTurns: true }, this.options.rpcTimeoutMs);
        state.joined.add(threadId);
        try {
            const latest = await rpc.request("thread/turns/list", { threadId, limit: 1, sortDirection: "desc" }, this.options.rpcTimeoutMs);
            const turn = Array.isArray(latest.data) ? rec(latest.data[0]) : null;
            const id = str(turn?.id);
            if (turn && id && turn.status === "inProgress")
                state.active.set(threadId, id);
            else
                state.active.delete(threadId);
        }
        catch (error) {
            this.log("debug", `reading the latest turn of ${threadId} failed: ${String(error)}`);
        }
    }
    /** Receipt for an explicit guide, including a guide that arrived after completion. */
    async steer(home, threadId, text, checkQuestion) {
        try {
            const { steered } = await this.submit(this.home(home), threadId, () => this.sendUnlocked(home, threadId, text, checkQuestion, true));
            return { accepted: true, started: !steered };
        }
        catch (error) {
            if (error instanceof DaemonError && error.code === "busy")
                throw new DaemonError("turn_changed", error.message);
            throw error;
        }
    }
    async submit(state, threadId, run) {
        if (state.submissions.has(threadId))
            throw new DaemonError("busy", "本轮正在处理其他消息");
        const submission = { changed: false };
        state.submissions.set(threadId, submission);
        try {
            return await run(submission);
        }
        finally {
            state.submissions.delete(threadId);
        }
    }
    /** Never load/resume a thread to compact it. Only a missing method permits
     * terminal fallback after submission. The rollout is still the final receipt. */
    async compactLoaded(home, threadId, beforeStart) {
        const state = this.homes.get(home);
        const rpc = state?.rpc;
        if (!state || !rpc?.open || !state.threads?.has(threadId))
            return false;
        return this.submit(state, threadId, async (submission) => {
            const check = () => {
                if (!rpc.open || state.rpc !== rpc || !state.threads?.has(threadId) || submission.changed ||
                    state.active.has(threadId) || this.hasPendingFor(threadId))
                    throw new DaemonError("busy", "Codex 会话状态已变化");
            };
            check();
            const timeout = Math.min(this.options.rpcTimeoutMs ?? RPC_TIMEOUT_MS, 2000);
            const [loaded, queue, turns] = await Promise.all([
                this.listLoaded(rpc, threadId),
                rpc.request("thread/queue/list", { threadId, limit: 1 }, timeout),
                rpc.request("thread/turns/list", { threadId, limit: 1, sortDirection: "desc" }, timeout),
            ]).catch(() => { throw new DaemonError("busy", "无法核对 Codex 状态"); });
            const last = Array.isArray(turns.data) && turns.data.length === 1 ? rec(turns.data[0]) : null;
            if (!loaded.has(threadId) || !Array.isArray(queue.data) || queue.data.length || queue.nextCursor != null ||
                !last || !["completed", "interrupted", "failed"].includes(String(last.status))) {
                throw new DaemonError("busy", "Codex 会话尚未就绪");
            }
            check();
            await beforeStart();
            check();
            try {
                await rpc.request("thread/compact/start", { threadId }, this.options.rpcTimeoutMs);
                return true;
            }
            catch (error) {
                if (error instanceof DaemonError && error.code === "read_only")
                    return false;
                throw new DaemonError("unknown", "压缩结果待确认");
            }
        });
    }
    /** Interrupt the verified active turn, then submit the prepared guidance once
     * on the same connection. Never resume, fork or rewrite history. */
    async regenerate(home, threadId, guidance, expectedText, expectedTurnId, canProceed, verifyOwner) {
        const state = home ? this.homes.get(home) : undefined;
        const rpc = state?.rpc;
        if (!state || !rpc?.open || !state.threads?.has(threadId))
            throw new DaemonError("read_only", "Codex 未连接到这个运行中的会话");
        if (!guidance.trim() || !expectedText.trim())
            throw new DaemonError("invalid", "无法确认要重新生成的消息");
        return this.submit(state, threadId, async (submission) => {
            const timeout = this.options.rpcTimeoutMs;
            const changed = () => new DaemonError("turn_changed", "Codex 轮次或原消息已变化，未重新发送");
            const check = () => {
                if (!rpc.open || state.rpc !== rpc || !state.threads?.has(threadId))
                    throw new DaemonError("stopped", "Codex 会话已断开，未重新发送");
                if (submission.changed || (canProceed && !canProceed()))
                    throw changed();
                if (this.hasPendingFor(threadId))
                    throw new DaemonError("busy", "请先处理 Codex 的待确认请求");
            };
            const latest = async (expectedId) => {
                check();
                const [loaded, queue] = await Promise.all([
                    this.listLoaded(rpc, threadId),
                    rpc.request("thread/queue/list", { threadId, limit: 1 }, timeout),
                ]);
                if (!loaded.has(threadId))
                    throw changed();
                if (!Array.isArray(queue.data) || queue.data.length || queue.nextCursor != null)
                    throw new DaemonError("busy", "无法确认 Codex 消息队列为空，未重新发送");
                check();
                const page = await rpc.request("thread/turns/list", { threadId, limit: 1, sortDirection: "desc", itemsView: "full" }, timeout);
                check();
                const turn = Array.isArray(page.data) && page.data.length === 1 ? rec(page.data[0]) : null;
                const id = turn?.id;
                if (!turn || !isCliNativeId(id) || (expectedId !== undefined && id !== expectedId) || !matchesPrompt(turn, expectedText))
                    throw changed();
                return { id, status: turn.status };
            };
            await verifyOwner?.();
            const target = await latest(expectedTurnId);
            check();
            const active = state.active.get(threadId);
            if (target.status !== "inProgress" || (active && active !== target.id))
                throw changed();
            submission.interrupting = target.id;
            const reply = await rpc.request("turn/interrupt", { threadId, turnId: target.id }, timeout);
            if (Object.keys(reply).length && reply.status !== "applied")
                throw changed();
            // An interrupt acknowledgement is not evidence of how the turn ended.
            // Wait briefly for history to catch up, but never reissue the interrupt.
            for (let attempt = 0;; attempt++) {
                const turn = await latest(target.id);
                check();
                if (turn.status === "interrupted")
                    break;
                if (turn.status !== "inProgress")
                    throw changed();
                if (attempt >= 10)
                    throw new DaemonError("unknown", "未确认 Codex 已中断本轮，未重新发送");
                await delay(100);
            }
            if (state.active.get(threadId) === target.id)
                state.active.delete(threadId);
            await verifyOwner?.();
            check();
            const input = [{ type: "text", text: guidance, text_elements: [] }];
            const started = await rpc.request("turn/start", { threadId, input }, timeout);
            const turn = rec(started.turn);
            if (!isCliNativeId(turn?.id) || turn.id === target.id || (turn.status !== "inProgress" && turn.status !== "completed")) {
                throw new DaemonError("unknown", "Codex 重新生成的投递结果待确认");
            }
            if (state.joined.has(threadId) && !submission.changed && turn.status === "inProgress")
                state.active.set(threadId, turn.id);
        });
    }
    /** Puts a message into the thread: steers the running turn, or starts a new one. */
    async send(home, threadId, text, checkQuestion) {
        return this.submit(this.home(home), threadId, () => this.sendUnlocked(home, threadId, text, checkQuestion));
    }
    async sendUnlocked(home, threadId, text, checkQuestion, steer = false) {
        await this.join(home, threadId);
        const { state, rpc } = await this.ready(home);
        const check = () => {
            if (!rpc.open || state.rpc !== rpc || !state.joined.has(threadId))
                throw new DaemonError("stopped", "Codex 会话已断开，未发送");
            if (this.hasPendingFor(threadId, home))
                throw new DaemonError("read_only", CODEX_INPUT_HINTS.dialog);
        };
        check();
        const input = [{ type: "text", text, text_elements: [] }];
        const running = state.active.get(threadId);
        // A join can outlive a card or overlap a different turn. Ordinary follow-ups may start a new turn.
        if (checkQuestion) {
            checkQuestion(running);
            if (state.submissions.get(threadId)?.changed || steer !== !!running)
                throw new DaemonError("turn_changed", "Codex 轮次已变更");
        }
        if (running) {
            try {
                const ack = await rpc.request("turn/steer", { threadId, expectedTurnId: running, input }, this.options.rpcTimeoutMs);
                if (ack?.turnId !== running)
                    throw new DaemonError("unknown", "引导的投递结果待确认");
                return { steered: true };
            }
            catch (error) {
                // the turn may have ended in the meantime; a lost connection is not that
                if (!rpc.open)
                    throw new DaemonError("unknown", "引导的投递结果待确认");
                if (checkQuestion || !(error instanceof DaemonError) || error.code !== "turn_changed")
                    throw error;
                check();
                if (state.active.has(threadId) && state.active.get(threadId) !== running) {
                    throw new DaemonError("read_only", "Codex 已进入另一轮，未发送");
                }
                state.active.delete(threadId);
                this.log("debug", `steering ${threadId} failed, starting a turn instead: ${String(error)}`);
            }
        }
        const started = await rpc.request("turn/start", { threadId, input }, this.options.rpcTimeoutMs);
        const id = str(rec(started.turn)?.id);
        if (!id)
            throw new DaemonError("unknown", "Codex 未确认新轮次");
        state.active.set(threadId, id);
        return { steered: false };
    }
    // -- notifications and approval requests ---------------------------------------------
    onNotification(home, method, params) {
        const state = this.homes.get(home);
        if (!state)
            return;
        const threadId = str(params.threadId);
        const submission = threadId && state.submissions.get(threadId);
        if (submission) {
            const turn = rec(params.turn);
            const interrupted = submission.interrupting && turn?.id === submission.interrupting && turn.status === "interrupted";
            if (method === "turn/started" || (method === "turn/completed" && !interrupted) ||
                method === "thread/queue/changed" || method === "thread/reverted" ||
                ((method === "item/started" || method === "item/completed") && rec(params.item)?.type === "userMessage")) {
                submission.changed = true;
            }
        }
        if (method === "turn/started" && threadId) {
            const id = str(rec(params.turn)?.id);
            if (id)
                state.active.set(threadId, id);
        }
        else if (method === "turn/completed" && threadId) {
            const turn = rec(params.turn);
            const finished = str(turn?.id);
            if (!finished || state.active.get(threadId) === finished)
                state.active.delete(threadId);
            if (finished) {
                for (const request of this.requests.values()) {
                    if (request.home === home && request.threadId === threadId && request.params.turnId === finished)
                        this.resolve(request, "terminal");
                }
            }
            if (isCliNativeId(threadId)) {
                const status = str(turn?.status);
                const reason = status === "interrupted" ? "interrupted" : status === "failed" ? "error" : "end";
                this.options.onTurnCompleted?.(cliRef("codex", threadId), reason, this.now());
            }
        }
        else if (method === "serverRequest/resolved") {
            const rpcId = params.requestId;
            for (const tracked of this.requests.values()) {
                if (tracked.home === home && tracked.rpcId === rpcId)
                    this.resolve(tracked, "terminal");
            }
        }
        else if (method === "thread/prediction/updated" && threadId && isCliNativeId(threadId)) {
            const result = rec(params.result);
            if (result?.type !== "completed")
                return;
            const turnId = str(params.sourceTurnId);
            const text = typeof result.text === "string" ? normalizeCliSuggestion(result.text) : "";
            this.options.emit({
                type: "cli.suggestion",
                ref: cliRef("codex", threadId),
                text,
                ...(turnId && turnId.length <= CLI_LIMITS.itemId ? { turnId } : {}),
            });
        }
        else if (method === "thread/closed" && threadId) {
            this.forgetThread(home, threadId);
        }
    }
    onRequest(home, rpc, rpcId, method, params) {
        const questions = method === QUESTION_METHOD ? protocolQuestions(params.questions) : undefined;
        const kind = questions ? "question" : APPROVALS[method];
        // anything else (and a question nothing here can answer) is left to the other clients of the daemon
        if (!kind)
            return;
        const threadId = str(params.threadId);
        if (!threadId || !isCliNativeId(threadId) || this.closed)
            return;
        for (const existing of this.requests.values()) {
            if (existing.home === home && existing.rpcId === rpcId)
                return;
        }
        const id = randomUUID();
        const ttl = this.options.ttlMs ?? REQUEST_TTL_MS;
        const timer = setTimeout(() => this.resolve(tracked, "timeout"), ttl);
        timer.unref?.();
        const tracked = { id, home, rpcId, threadId, kind, params, ...(questions ? { questions } : {}), expiresAt: this.now() + ttl, timer, rpc };
        this.requests.set(id, tracked);
        this.announce(tracked);
    }
    announce(tracked) {
        if (tracked.kind === "question") {
            const entries = tracked.questions ?? [];
            return this.options.emit({
                type: "cli.request",
                ref: cliRef("codex", tracked.threadId),
                id: tracked.id,
                kind: "question",
                tool: "request_user_input",
                summary: clipUnits(entries.map((entry) => entry.title).join("\n"), CLI_LIMITS.requestDescription),
                questions: entries.map((entry) => entry.card),
                expiresAt: tracked.expiresAt,
            });
        }
        return this.options.emit({
            type: "cli.request",
            ref: cliRef("codex", tracked.threadId),
            id: tracked.id,
            kind: "permission",
            tool: tracked.kind,
            summary: summaryOf(tracked.kind, tracked.params),
            ...detailOf(tracked.kind, tracked.params),
            // accepted for the session: `acceptForSession` for commands and edits, scope `session` for permissions
            always: true,
            expiresAt: tracked.expiresAt,
        });
    }
    /** Closes a request on our side and tells Core why. The daemon's own request is left as it is. */
    resolve(tracked, by) {
        if (this.requests.get(tracked.id) !== tracked)
            return;
        clearTimeout(tracked.timer);
        this.requests.delete(tracked.id);
        this.options.emit({ type: "cli.request.resolved", id: tracked.id, by });
    }
    /** Core came back: its copies were closed with the old link, so announce the open ones again. */
    relink() {
        for (const tracked of this.requests.values())
            this.announce(tracked);
    }
    /** Whether an approval of this thread is open. */
    hasPendingFor(threadId, home) {
        for (const tracked of this.requests.values())
            if (tracked.threadId === threadId && (!home || tracked.home === home))
                return true;
        return false;
    }
    /** Whether the request belongs to a daemon thread. */
    owns(requestId) {
        return this.requests.has(requestId);
    }
    /** Session ref owning an open daemon request, if any. */
    refOf(requestId) {
        const tracked = this.requests.get(requestId);
        return tracked ? cliRef("codex", tracked.threadId) : undefined;
    }
    /** Answers an approval: allow accepts it (for the rest of the session with `always`), deny declines it.
     * Throws DaemonError not_found when it is closed. */
    answer(args) {
        const tracked = this.requests.get(args.id);
        if (!tracked)
            throw new DaemonError("not_found", "request is closed");
        if (this.now() >= tracked.expiresAt) {
            this.resolve(tracked, "timeout");
            throw new DaemonError("not_found", "request has expired");
        }
        if (!tracked.rpc.open || this.homes.get(tracked.home)?.rpc !== tracked.rpc) {
            this.resolve(tracked, "gone");
            throw new DaemonError("not_found", "request is closed");
        }
        const allow = args.decision === "allow";
        const session = allow && args.always === true;
        let result;
        if (tracked.kind === "question") {
            // each answer is filed under the id of the question it answers; a dismissed card answers none
            const answers = Object.create(null);
            for (const entry of tracked.questions ?? []) {
                const value = allow ? args.answers?.[entry.card.question]?.trim() : undefined;
                if (allow && !value)
                    throw new DaemonError("invalid", "every question needs an answer");
                if (value && entry.id)
                    answers[entry.id] = { answers: [value] };
            }
            result = { answers };
        }
        else if (tracked.kind === "permissions") {
            const asked = rec(tracked.params.permissions) ?? {};
            result = allow ? { permissions: grantedOf(asked), scope: session ? "session" : "turn" } : { permissions: {}, scope: "turn" };
        }
        else {
            result = { decision: allow ? (session ? "acceptForSession" : "accept") : "decline" };
        }
        if (!tracked.rpc.respond(tracked.rpcId, result)) {
            this.resolve(tracked, "gone");
            throw new DaemonError("not_found", "request is closed");
        }
        // Core closes its copy when this answer succeeds, so no resolved message goes back.
        clearTimeout(tracked.timer);
        this.requests.delete(tracked.id);
        return "ok";
    }
    /** Ends every proxy connection (the daemon itself is untouched). */
    close() {
        this.closed = true;
        for (const tracked of this.requests.values()) {
            clearTimeout(tracked.timer);
            this.requests.delete(tracked.id);
        }
        for (const state of this.homes.values())
            state.rpc?.close();
        this.homes.clear();
    }
}
/** The questions of a `request_user_input`, or undefined when one lacks a usable id (two answers cannot share one). */
function protocolQuestions(value) {
    const entries = parseCodexAsyncQuestions({ questions: value });
    if (!entries)
        return undefined;
    const ids = new Set();
    for (const entry of entries) {
        if (!entry.id || entry.id.length > MAX_QUESTION_ID || ids.has(entry.id))
            return undefined;
        ids.add(entry.id);
    }
    return entries;
}
function grantedOf(asked) {
    const granted = {};
    if (asked.fileSystem)
        granted.fileSystem = asked.fileSystem;
    if (asked.network)
        granted.network = asked.network;
    return granted;
}
/** Preserve argv boundaries and the actual once-only grant, not just the agent's stated reason. */
function detailOf(kind, params) {
    const action = kind === "permissions"
        ? { scope: "turn", permissions: grantedOf(rec(params.permissions) ?? {}) }
        : kind === "shell"
            ? { command: params.command, additionalPermissions: params.additionalPermissions, networkApprovalContext: params.networkApprovalContext }
            : { grantRoot: params.grantRoot, changes: params.changes };
    return { detail: clipUnits(JSON.stringify({ ...action, cwd: params.cwd, reason: params.reason }), CLI_LIMITS.requestDetail) };
}
function summaryOf(kind, params) {
    const command = Array.isArray(params.command) ? params.command.filter((part) => typeof part === "string").join(" ") : str(params.command);
    const parts = kind === "shell"
        ? [command, str(params.reason), str(params.cwd)]
        : kind === "apply_patch"
            ? [str(params.reason), str(params.grantRoot)]
            : [str(params.reason), str(params.cwd)];
    return clipUnits(parts.find((part) => part !== undefined) ?? "", CLI_LIMITS.requestDescription);
}
