// ZCode's stdio NDJSON `app-server` transport.
// Unlike JSON-RPC 2.0 / ACP, ZCode's Zod strict schemas omit the `jsonrpc`
// envelope field: requests are `{ id, method, params }`, notifications are
// `{ method, params }`, and responses are `{ id, result }` or `{ id, error }`.
import { StringDecoder } from "node:string_decoder";
import { killCliTree, spawnCli } from "../../procs.ts";
const MAX_LINE = 8 * 1024 * 1024;
export function asZcodeRecord(value) {
    return typeof value === "object" && value !== null && !Array.isArray(value) ? value : {};
}
export function asZcodeString(value) {
    return typeof value === "string" ? value : "";
}
export function asZcodeArray(value) {
    return Array.isArray(value) ? value : [];
}
export class ZcodeProtocolError extends Error {
    rpcCode;
    constructor(rpcCode, message) {
        super(message);
        this.rpcCode = rpcCode;
    }
}
export class ZcodeAppServer {
    inbound;
    disconnected;
    child;
    decoder = new StringDecoder("utf8");
    pending = new Map();
    exited;
    buffer = "";
    nextId = 0;
    stopped;
    closed = false;
    constructor(spawn, inbound, disconnected) {
        this.inbound = inbound;
        this.disconnected = disconnected;
        this.child = spawnCli(spawn.command, spawn.args, {
            cwd: spawn.cwd,
            env: spawn.env,
            stdio: ["pipe", "pipe", "pipe"],
        });
        this.child.stderr.resume();
        this.child.stdout.on("data", (chunk) => this.receive(this.decoder.write(chunk)));
        this.child.on("error", () => this.fail("无法启动 ZCode"));
        this.exited = new Promise((resolve) => this.child.once("close", () => {
            this.fail("ZCode 已断开");
            resolve();
        }));
    }
    get pid() {
        return this.child.pid;
    }
    get isClosed() {
        return this.closed;
    }
    call(method, params, timeout = 15_000) {
        const id = ++this.nextId;
        let settleWriteDeadline;
        const writeDeadline = new Promise((resolve, reject) => {
            settleWriteDeadline = (error) => {
                if (error)
                    reject(error);
                else
                    resolve();
            };
        });
        void writeDeadline.catch(() => { });
        const result = new Promise((resolve, reject) => {
            const succeedBoth = (value) => {
                settleWriteDeadline?.();
                resolve(value);
            };
            const failBoth = (error) => {
                settleWriteDeadline?.(error);
                reject(error);
            };
            const timer = setTimeout(() => {
                this.pending.delete(id);
                failBoth(new ZcodeProtocolError(undefined, "ZCode 响应超时"));
            }, timeout);
            timer.unref();
            this.pending.set(id, { resolve: succeedBoth, reject: failBoth, timer });
        });
        const envelope = params === undefined ? { id, method } : { id, method, params };
        const rawWrite = this.write(envelope).catch((error) => {
            this.complete(id)?.reject(error);
            throw error;
        });
        const written = Promise.race([rawWrite, writeDeadline]);
        void rawWrite.catch(() => { });
        void written.catch(() => { });
        void result.catch(() => { });
        return { written, result };
    }
    async request(method, params, timeout) {
        const { written, result } = this.call(method, params, timeout);
        await written;
        return result;
    }
    notify(method, params) {
        return this.write(params === undefined ? { method } : { method, params });
    }
    respond(id, result) {
        return this.write({ id, result });
    }
    refuse(id, code = -32601, message = "Unsupported ZCode request") {
        return this.write({ id, error: { code, message } });
    }
    close() {
        this.stopped ??= this.stop();
        return this.stopped;
    }
    async stop() {
        this.fail("ZCode 已断开");
        this.child.stdin.end();
        let timer;
        await Promise.race([
            this.exited,
            new Promise((resolve) => {
                timer = setTimeout(resolve, 750);
                timer.unref();
            }),
        ]);
        clearTimeout(timer);
        if (!(await killCliTree(this.child, 1000)))
            throw new ZcodeProtocolError(undefined, "ZCode 仍在退出");
    }
    write(message) {
        if (this.closed)
            return Promise.reject(new ZcodeProtocolError(undefined, "ZCode 已断开"));
        return new Promise((resolve, reject) => {
            this.child.stdin.write(JSON.stringify(message) + "\n", (error) => {
                if (error)
                    reject(new ZcodeProtocolError(undefined, "写入 ZCode 的结果未知"));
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
            message = asZcodeRecord(JSON.parse(line));
        }
        catch {
            return;
        }
        if (typeof message.method === "string") {
            const id = typeof message.id === "number" || typeof message.id === "string" ? message.id : undefined;
            this.inbound(message.method, asZcodeRecord(message.params), id);
            return;
        }
        if (typeof message.id !== "number")
            return;
        const pending = this.complete(message.id);
        if (!pending)
            return;
        if (message.error) {
            const error = asZcodeRecord(message.error);
            pending.reject(new ZcodeProtocolError(typeof error.code === "number" ? error.code : undefined, asZcodeString(error.message) || "ZCode 请求失败"));
        }
        else {
            pending.resolve(asZcodeRecord(message.result));
        }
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
            this.complete(id)?.reject(new ZcodeProtocolError(undefined, message));
        this.disconnected();
    }
}
