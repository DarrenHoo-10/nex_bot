import { mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync, existsSync } from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { afterEach, describe, expect, it } from "vitest";
import { stopHerdrCoreIfIdle, sweepIdleHerdrCores } from "./hc-sweep.ts";
import { pruneStagedRuntimes } from "./hc.ts";
const cleanups = [];
afterEach(() => {
    for (const cleanup of cleanups.splice(0))
        cleanup();
});
/** A stand-in for herdr-core's plain JSON-RPC lines: hello, terminal.list, server.stop. */
async function fakeCore(states) {
    const calls = [];
    const socket = process.platform === "win32"
        ? `\\\\.\\pipe\\nexbot-hc-test-${randomBytes(4).toString("hex")}`
        : path.join(mkdtempSync(path.join(os.tmpdir(), "hc-sweep-")), "core.sock");
    const server = net.createServer((connection) => {
        let buffer = "";
        connection.on("data", (chunk) => {
            buffer += chunk.toString("utf8");
            let newline;
            while ((newline = buffer.indexOf("\n")) >= 0) {
                const message = JSON.parse(buffer.slice(0, newline));
                buffer = buffer.slice(newline + 1);
                calls.push(message.method);
                const result = message.method === "terminal.list"
                    ? { terminals: states.map((state, index) => ({ address: `t-${index}`, state })), hidden_finished: 0, machines: [] }
                    : message.method === "server.stop" ? { stopped: true } : { framed: false };
                connection.write(`${JSON.stringify({ jsonrpc: "2.0", id: message.id, result })}\n`);
                if (message.method === "server.stop") {
                    connection.end();
                    server.close();
                }
            }
        });
    });
    await new Promise((resolve) => server.listen(socket, resolve));
    cleanups.push(() => server.close());
    return { socket, calls };
}
describe("stopping idle herdr-core servers", () => {
    it("stops a server whose terminals all finished", async () => {
        const core = await fakeCore(["finished", "finished"]);
        expect(await stopHerdrCoreIfIdle(core.socket)).toBe("stopped");
        expect(core.calls).toEqual(["hello", "terminal.list", "server.stop"]);
    });
    it("leaves a server with a live terminal alone", async () => {
        const core = await fakeCore(["finished", "live"]);
        expect(await stopHerdrCoreIfIdle(core.socket)).toBe("busy");
        expect(core.calls).not.toContain("server.stop");
    });
    it("reports a socket nobody listens on as unreachable", async () => {
        const socket = process.platform === "win32" ? `\\\\.\\pipe\\nexbot-hc-none-${randomBytes(4).toString("hex")}` : path.join(os.tmpdir(), `none-${randomBytes(4).toString("hex")}.sock`);
        expect(await stopHerdrCoreIfIdle(socket, 1000)).toBe("unreachable");
    });
    it("never touches its own server and counts what it stopped", async () => {
        const asked = [];
        const stopped = await sweepIdleHerdrCores({
            platform: "win32", dataDir: "", tmpdir: "",
            own: "\\\\.\\pipe\\nexbot-hc-aaaaaaaa",
            sockets: ["\\\\.\\pipe\\nexbot-hc-AAAAAAAA", "\\\\.\\pipe\\nexbot-hc-bbbbbbbb", "\\\\.\\pipe\\nexbot-hc-cccccccc"],
            stop: async (socket) => {
                asked.push(socket);
                return socket.endsWith("bbbbbbbb") ? "stopped" : "busy";
            },
        });
        expect(asked).toEqual(["\\\\.\\pipe\\nexbot-hc-bbbbbbbb", "\\\\.\\pipe\\nexbot-hc-cccccccc"]);
        expect(stopped).toBe(1);
    });
    it("never globally scans other scopes when no registered sockets are provided (R04)", async () => {
        const asked = [];
        const stopped = await sweepIdleHerdrCores({
            platform: "win32",
            dataDir: "",
            tmpdir: os.tmpdir(),
            own: "\\\\.\\pipe\\nexbot-hc-0123456789abcdef",
            stop: async (socket) => {
                asked.push(socket);
                return "stopped";
            },
        });
        expect(asked).toEqual([]);
        expect(stopped).toBe(0);
    });
    it("reports per-endpoint outcomes for registered 16-hex endpoints", async () => {
        const outcomes = [];
        const stopped = await sweepIdleHerdrCores({
            platform: "win32",
            dataDir: "",
            tmpdir: "",
            own: "\\\\.\\pipe\\nexbot-hc-0000000000000001",
            sockets: [
                "\\\\.\\pipe\\nexbot-hc-0000000000000001",
                "\\\\.\\pipe\\nexbot-hc-0000000000000002",
                "\\\\.\\pipe\\nexbot-hc-0000000000000003",
            ],
            stop: async (socket) => (socket.endsWith("2") ? "stopped" : "unreachable"),
            onOutcome: (socket, outcome) => outcomes.push([socket, outcome]),
        });
        expect(stopped).toBe(1);
        expect(outcomes).toEqual([
            ["\\\\.\\pipe\\nexbot-hc-0000000000000002", "stopped"],
            ["\\\\.\\pipe\\nexbot-hc-0000000000000003", "unreachable"],
        ]);
    });
    it("reports server.stop RPC errors, negative/empty replies, unacknowledged disconnects, still-listening sockets, and timeouts as unknown (P2.02)", async () => {
        const mkBadCore = async (mode) => {
            const socket = process.platform === "win32"
                ? `\\\\.\\pipe\\nexbot-hc-bad-${randomBytes(4).toString("hex")}`
                : path.join(mkdtempSync(path.join(os.tmpdir(), "hc-sweep-bad-")), "core.sock");
            const server = net.createServer((connection) => {
                let buffer = "";
                connection.on("data", (chunk) => {
                    buffer += chunk.toString("utf8");
                    let newline;
                    while ((newline = buffer.indexOf("\n")) >= 0) {
                        const message = JSON.parse(buffer.slice(0, newline));
                        buffer = buffer.slice(newline + 1);
                        if (message.method === "server.stop") {
                            if (mode === "error") {
                                connection.write(`${JSON.stringify({ jsonrpc: "2.0", id: message.id, error: { code: -1, message: "denied" } })}\n`);
                            }
                            else if (mode === "negative") {
                                connection.write(`${JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { stopped: false } })}\n`);
                            }
                            else if (mode === "empty") {
                                connection.write(`${JSON.stringify({ jsonrpc: "2.0", id: message.id, result: {} })}\n`);
                            }
                            else if (mode === "stays-alive") {
                                // Claims stopped: true but never actually closes the listening socket.
                                connection.write(`${JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { stopped: true } })}\n`);
                            }
                            else if (mode === "crash-no-ack") {
                                // Drops connection and closes listener WITHOUT ever sending a positive RPC reply.
                                connection.destroy();
                                server.close();
                            }
                            return;
                        }
                        const result = message.method === "terminal.list"
                            ? { terminals: [], hidden_finished: 0, machines: [] }
                            : { framed: false };
                        connection.write(`${JSON.stringify({ jsonrpc: "2.0", id: message.id, result })}\n`);
                    }
                });
            });
            await new Promise((resolve) => server.listen(socket, resolve));
            cleanups.push(() => server.close());
            return socket;
        };
        expect(await stopHerdrCoreIfIdle(await mkBadCore("error"), 500)).toBe("unknown");
        expect(await stopHerdrCoreIfIdle(await mkBadCore("negative"), 500)).toBe("unknown");
        expect(await stopHerdrCoreIfIdle(await mkBadCore("empty"), 500)).toBe("unknown");
        expect(await stopHerdrCoreIfIdle(await mkBadCore("crash-no-ack"), 500)).toBe("unknown");
        expect(await stopHerdrCoreIfIdle(await mkBadCore("stays-alive"), 250)).toBe("unknown");
        expect(await stopHerdrCoreIfIdle(await mkBadCore("timeout"), 200)).toBe("unknown");
    });
    it("cancels an in-flight terminal.list probe immediately on AbortSignal so a late empty list never triggers server.stop (R9.01)", async () => {
        const calls = [];
        let listReqId = null;
        let serverConn = null;
        let listReceived;
        const listArrived = new Promise((resolve) => { listReceived = resolve; });
        const socket = process.platform === "win32"
            ? `\\\\.\\pipe\\nexbot-hc-abort-${randomBytes(4).toString("hex")}`
            : path.join(mkdtempSync(path.join(os.tmpdir(), "hc-sweep-abort-")), "core.sock");
        const server = net.createServer((connection) => {
            serverConn = connection;
            let buffer = "";
            connection.on("data", (chunk) => {
                buffer += chunk.toString("utf8");
                let newline;
                while ((newline = buffer.indexOf("\n")) >= 0) {
                    const message = JSON.parse(buffer.slice(0, newline));
                    buffer = buffer.slice(newline + 1);
                    calls.push(message.method);
                    if (message.method === "hello") {
                        connection.write(`${JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { framed: false } })}\n`);
                    }
                    else if (message.method === "terminal.list") {
                        listReqId = message.id;
                        listReceived();
                    }
                }
            });
        });
        await new Promise((resolve) => server.listen(socket, resolve));
        cleanups.push(() => server.close());
        const ac = new AbortController();
        const probe = stopHerdrCoreIfIdle(socket, { timeoutMs: 5000, signal: ac.signal });
        await listArrived;
        // Abort BEFORE replying to terminal.list -> probe resolves immediately and destroys socket
        ac.abort();
        expect(await probe).toBe("unknown");
        // Attempting to send a late empty terminal.list reply cannot trigger server.stop
        try {
            if (serverConn && listReqId !== null) {
                serverConn.write(`${JSON.stringify({ jsonrpc: "2.0", id: listReqId, result: { terminals: [], hidden_finished: 0, machines: [] } })}\n`);
            }
        }
        catch { /* socket already destroyed */ }
        await new Promise((r) => setTimeout(r, 40));
        expect(calls).toEqual(["hello", "terminal.list"]);
        expect(calls).not.toContain("server.stop");
    });
});
describe("pruning staged herdr-core copies", () => {
    it("removes other versions and old unfinished stages, keeps the current one and a fresh stage", () => {
        const root = mkdtempSync(path.join(os.tmpdir(), "hc-runtime-"));
        cleanups.push(() => rmSync(root, { recursive: true, force: true }));
        const make = (name) => {
            const dir = path.join(root, name);
            mkdirSync(path.join(dir, "conpty"), { recursive: true });
            writeFileSync(path.join(dir, "herdr-core.exe"), "x");
            writeFileSync(path.join(dir, "conpty", "OpenConsole.exe"), "x");
            return dir;
        };
        const current = make("0.1.21-aaaaaaaaaaaa");
        const old = make("0.1.20-bbbbbbbbbbbb");
        const staleStage = make(".stage-1-deadbeef");
        const freshStage = make(".stage-2-cafebabe");
        const hourAgo = new Date(Date.now() - 2 * 3_600_000);
        utimesSync(staleStage, hourAgo, hourAgo);
        const removed = pruneStagedRuntimes(root, current);
        expect(removed.sort()).toEqual([old, staleStage].sort());
        expect(existsSync(current)).toBe(true);
        expect(existsSync(freshStage)).toBe(true);
    });
});
