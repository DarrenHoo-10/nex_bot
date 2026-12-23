// AGY's public stdio ACP transport. Authentication and settings stay with the
// user's CLI profile. The client never forwards raw subprocess diagnostics.
import { StringDecoder } from "node:string_decoder";
import { killCliTree, spawnCli } from "../../procs.ts";
import { agyRecord, agyString } from "./agy-native.ts";
const MAX_LINE = 8 * 1024 * 1024;
const PROMPT_IDLE = 15 * 60_000;
export class AgyAcpError extends Error {
    rpcCode;
    constructor(rpcCode, message) {
        super(message);
        this.rpcCode = rpcCode;
    }
}
export class AgyAcp {
    inbound;
    disconnected;
    child;
    decoder = new StringDecoder("utf8");
    pending = new Map();
    exited;
    buffer = "";
    id = 0;
    stopped;
    closed = false;
    capabilities = {};
    constructor(executable, cwd, env, inbound, disconnected, profileArgs = []) {
        this.inbound = inbound;
        this.disconnected = disconnected;
        this.child = spawnCli(executable, ["acp", ...profileArgs], {
            cwd, env: { ...env, AGY_CLI_DISABLE_AUTO_UPDATE: "true" }, stdio: ["pipe", "pipe", "pipe"],
        });
        this.child.stderr.resume();
        this.child.stdout.on("data", (chunk) => this.receive(this.decoder.write(chunk)));
        this.child.on("error", () => this.fail("无法启动 Antigravity CLI"));
        this.exited = new Promise((resolve) => this.child.once("close", () => {
            this.fail("Antigravity CLI 已断开");
            resolve();
        }));
    }
    get pid() { return this.child.pid; }
    async initialize() {
        const response = await this.request("initialize", {
            protocolVersion: 1,
            clientInfo: { name: "nexagent", title: "NexAgent", version: "1" },
            clientCapabilities: { elicitation: { form: {} } },
        });
        if (response.protocolVersion !== 1)
            throw new AgyAcpError(undefined, "Antigravity CLI 的 ACP 版本不兼容");
        this.capabilities = agyRecord(response.agentCapabilities);
    }
    call(method, params, timeout = 8000) {
        const id = ++this.id;
        const result = new Promise((resolve, reject) => {
            const timer = setTimeout(() => {
                this.pending.delete(id);
                reject(new AgyAcpError(undefined, "Antigravity CLI 响应超时"));
            }, timeout);
            timer.unref();
            this.pending.set(id, { resolve, reject, timer, isPrompt: method === "session/prompt" });
        });
        const written = this.write({ jsonrpc: "2.0", id, method, params }).catch((error) => {
            this.complete(id)?.reject(error);
            throw error;
        });
        // Both promises may reject before the caller can await the other one.
        void written.catch(() => { });
        void result.catch(() => { });
        return { written, result };
    }
    async request(method, params, timeout) {
        const { written, result } = this.call(method, params, timeout);
        await written;
        return result;
    }
    prompt(params) {
        return this.call("session/prompt", params, PROMPT_IDLE);
    }
    cancel(sessionId) {
        return this.write({ jsonrpc: "2.0", method: "session/cancel", params: { sessionId } });
    }
    respond(id, result) {
        return this.write({ jsonrpc: "2.0", id, result });
    }
    refuse(id, code = -32601) {
        return this.write({ jsonrpc: "2.0", id, error: { code, message: "Unsupported ACP request" } });
    }
    close() {
        this.stopped ??= this.stop();
        return this.stopped;
    }
    async stop() {
        this.fail("Antigravity CLI 已断开");
        this.child.stdin.end();
        let timer;
        await Promise.race([this.exited, new Promise((resolve) => {
                timer = setTimeout(resolve, 750);
                timer.unref();
            })]);
        clearTimeout(timer);
        if (!await killCliTree(this.child, 1000))
            throw new AgyAcpError(undefined, "Antigravity CLI 仍在退出");
    }
    write(message) {
        if (this.closed)
            return Promise.reject(new AgyAcpError(undefined, "Antigravity CLI 已断开"));
        return new Promise((resolve, reject) => {
            this.child.stdin.write(JSON.stringify(message) + "\n", (error) => {
                if (error)
                    reject(new AgyAcpError(undefined, "写入 Antigravity CLI 的结果未知"));
                else
                    resolve();
            });
        });
    }
    receive(text) {
        if (this.closed)
            return;
        this.buffer += text;
        let newline;
        while ((newline = this.buffer.indexOf("\n")) >= 0) {
            if (newline > MAX_LINE) {
                void this.close().catch(() => { });
                return;
            }
            const line = this.buffer.slice(0, newline).trim();
            this.buffer = this.buffer.slice(newline + 1);
            if (line.startsWith("{"))
                this.message(line);
        }
        if (this.buffer.length > MAX_LINE)
            void this.close().catch(() => { });
    }
    message(line) {
        let message;
        try {
            message = agyRecord(JSON.parse(line));
        }
        catch {
            return;
        }
        if (message.jsonrpc !== "2.0")
            return;
        if (typeof message.method === "string") {
            if (message.method === "session/update") {
                for (const pending of this.pending.values())
                    if (pending.isPrompt)
                        pending.timer.refresh();
            }
            const id = typeof message.id === "number" || typeof message.id === "string" ? message.id : undefined;
            this.inbound(message.method, agyRecord(message.params), id);
            return;
        }
        if (typeof message.id !== "number")
            return;
        const pending = this.complete(message.id);
        if (!pending)
            return;
        if (message.error) {
            const error = agyRecord(message.error);
            pending.reject(new AgyAcpError(typeof error.code === "number" ? error.code : undefined, agyString(error.message) || "Antigravity CLI 请求失败"));
        }
        else
            pending.resolve(agyRecord(message.result));
    }
    complete(id) {
        const pending = this.pending.get(id);
        if (pending) {
            clearTimeout(pending.timer);
            this.pending.delete(id);
        }
        return pending;
    }
    fail(message) {
        if (this.closed)
            return;
        this.closed = true;
        for (const id of this.pending.keys())
            this.complete(id)?.reject(new AgyAcpError(undefined, message));
        this.disconnected();
    }
}
