// Retires previously registered herdr-core servers of THIS profile that nobody uses any more.
//
// Every authenticated (osUser, profileDir, origin, workspaceCoreId, deviceId) scope gets its own
// herdr-core session (see bridge.ts `scopeFor`), started detached so its terminals outlive the client.
// To prevent cross-profile / cross-account interference (R04: e.g., another profile that just started
// herdr-core before launching its first live terminal), sweeping NEVER globally scans `\\.\pipe\` or
// `$TMPDIR` for arbitrary scopes. Only endpoints explicitly registered in this profile's own store are
// candidates for idle retirement, and servers with any live terminal are always left alone.
import { readdirSync } from "node:fs";
import net from "node:net";
import path from "node:path";
const HASH = /^[0-9a-f]{8}(?:[0-9a-f]{8})?$/;
/** Diagnostic helper: lists NexBot-formatted sockets inside this profile's own `<dataDir>/hc` directory only.
 * Never scans global `\\.\pipe\` or `$TMPDIR` across unrelated profiles/accounts. */
export function herdrCoreSockets(input) {
    const found = [];
    if (input.platform === "win32" || !input.dataDir)
        return found;
    const inData = path.posix.join(input.dataDir.replace(/\\/g, "/"), "hc");
    for (const name of safeList(inData)) {
        if (name.endsWith(".sock") && HASH.test(name.slice(0, -5)))
            found.push(path.posix.join(inData, name));
    }
    return found;
}
function safeList(dir) {
    try {
        return readdirSync(dir);
    }
    catch {
        return [];
    }
}
const DEFINITE_NOT_LISTENING_CODES = new Set(["ENOENT", "ECONNREFUSED", "ENOTSOCK"]);
function isDefiniteNotListeningError(error) {
    const code = error?.code;
    return typeof code === "string" && DEFINITE_NOT_LISTENING_CODES.has(code);
}
function isPositiveStopResult(result) {
    if (result === true)
        return true;
    if (result && typeof result === "object" && !Array.isArray(result)) {
        const obj = result;
        if (obj.stopped === true || obj.ok === true)
            return true;
    }
    return false;
}
/** Single connect probe distinguishing definite-gone (`ENOENT`/`ECONNREFUSED`), still-listening, and ambiguous errors (`EACCES`, `EMFILE`, etc.). */
function probeSocketOnce(socket, timeoutMs) {
    return new Promise((resolve) => {
        let settled = false;
        const probe = net.connect(socket);
        const done = (state) => {
            if (settled)
                return;
            settled = true;
            clearTimeout(timer);
            probe.destroy();
            resolve(state);
        };
        const timer = setTimeout(() => done("unknown"), Math.max(50, timeoutMs));
        timer.unref?.();
        probe.once("connect", () => done("alive"));
        probe.once("error", (err) => done(isDefiniteNotListeningError(err) ? "gone" : "unknown"));
    });
}
/** Polls until the endpoint is definitively no longer listening (`ENOENT`/`ECONNREFUSED`), or returns `"unknown"` (P2.02). */
async function confirmSocketGone(socket, timeoutMs = 600) {
    const deadline = Date.now() + Math.max(100, timeoutMs);
    while (Date.now() < deadline) {
        const remaining = Math.max(50, deadline - Date.now());
        const state = await probeSocketOnce(socket, Math.min(200, remaining));
        if (state === "gone")
            return "gone";
        if (state === "unknown")
            return "unknown";
        if (Date.now() >= deadline)
            break;
        await new Promise((r) => {
            const t = setTimeout(r, 40);
            t.unref?.();
        });
    }
    return "unknown";
}
/** Asks one server for its terminals (plain JSON-RPC lines) and stops it only when none is live.
 * Requires positive `server.stop` acknowledgement AND confirmed endpoint exit (`ENOENT`/`ECONNREFUSED`);
 * errors, negative/empty replies, permission errors, and timeouts are strictly reported as `"unknown"` (P2.02).
 * When `signal` aborts BEFORE `server.stop` is written, the probe socket is immediately destroyed so a late
 * `terminal.list` reply can NEVER trigger `server.stop` (R9.01). If `server.stop` was already written,
 * settlement runs to completion so callers keep their endpoint lock until the stop finishes. */
export function stopHerdrCoreIfIdle(socket, timeoutMsOrOptions = 3000) {
    const timeoutMs = typeof timeoutMsOrOptions === "number" ? timeoutMsOrOptions : (timeoutMsOrOptions.timeoutMs ?? 3000);
    const signal = typeof timeoutMsOrOptions === "number" ? undefined : timeoutMsOrOptions.signal;
    if (signal?.aborted)
        return Promise.resolve("unknown");
    return new Promise((resolve) => {
        let settled = false;
        let verifyingExit = false;
        let buffer = "";
        let stopSent = false;
        let stopConfirmed = false;
        const startedAt = Date.now();
        const connection = net.connect(socket);
        const onAbort = () => {
            // Cancel immediately if we have NOT yet written server.stop so no late server.stop can ever be issued (R9.01).
            if (!stopSent)
                finish("unknown");
        };
        const cleanupSignal = () => {
            signal?.removeEventListener("abort", onAbort);
        };
        const finish = (outcome) => {
            if (settled)
                return;
            settled = true;
            clearTimeout(timer);
            cleanupSignal();
            connection.destroy();
            resolve(outcome);
        };
        signal?.addEventListener("abort", onAbort, { once: true });
        // Never count a timeout as "stopped": the server may still be running.
        const timer = setTimeout(() => finish("unknown"), timeoutMs);
        timer.unref?.();
        const write = (id, method, params) => {
            if (settled)
                return;
            try {
                connection.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
            }
            catch {
                finish("unknown");
            }
        };
        const verifyStoppedExit = () => {
            if (settled || verifyingExit)
                return;
            verifyingExit = true;
            clearTimeout(timer);
            cleanupSignal();
            connection.destroy();
            const remaining = Math.max(150, Math.min(800, timeoutMs - (Date.now() - startedAt)));
            void confirmSocketGone(socket, remaining).then((state) => {
                if (settled)
                    return;
                settled = true;
                resolve(state === "gone" ? "stopped" : "unknown");
            });
        };
        connection.on("error", (err) => {
            if (verifyingExit)
                return;
            // Only proceed to stopped exit verification AFTER an explicit positive server.stop RPC acknowledgement (P2.02).
            if (stopConfirmed)
                verifyStoppedExit();
            else if (stopSent)
                finish("unknown");
            else
                finish(isDefiniteNotListeningError(err) ? "unreachable" : "unknown");
        });
        connection.on("close", () => {
            if (verifyingExit)
                return;
            if (stopConfirmed)
                verifyStoppedExit();
            else
                finish("unknown");
        });
        connection.on("connect", () => {
            if (signal?.aborted)
                return finish("unknown");
            write(1, "hello", {});
        });
        connection.on("data", (chunk) => {
            if (settled)
                return;
            buffer += chunk.toString("utf8");
            let newline;
            while ((newline = buffer.indexOf("\n")) >= 0) {
                if (settled)
                    return;
                const line = buffer.slice(0, newline).trim();
                buffer = buffer.slice(newline + 1);
                if (!line)
                    continue;
                let message;
                try {
                    message = JSON.parse(line);
                }
                catch {
                    continue;
                }
                if (message.id === 1) {
                    if (message.error || signal?.aborted)
                        return finish("unknown");
                    write(2, "terminal.list", { all: true });
                }
                else if (message.id === 2) {
                    if (signal?.aborted)
                        return finish("unknown");
                    const terminals = message.result?.terminals;
                    if (message.error || !Array.isArray(terminals))
                        return finish("unknown");
                    if (terminals.some((terminal) => terminal?.state === "live"))
                        return finish("busy");
                    if (signal?.aborted)
                        return finish("unknown");
                    stopSent = true;
                    write(3, "server.stop", {});
                }
                else if (message.id === 3) {
                    if (message.error || !isPositiveStopResult(message.result))
                        return finish("unknown");
                    stopConfirmed = true;
                    verifyStoppedExit();
                }
            }
        });
    });
}
/** Stops previously registered idle herdr-core servers belonging to this profile. Returns how many were stopped. */
export async function sweepIdleHerdrCores(options) {
    const own = options.own.toLowerCase();
    const sockets = (options.sockets ?? []).filter((socket) => socket.toLowerCase() !== own);
    if (sockets.length === 0)
        return 0;
    const stop = options.stop ?? stopHerdrCoreIfIdle;
    let stopped = 0;
    for (const socket of sockets) {
        const outcome = await stop(socket).catch(() => "unknown");
        options.onOutcome?.(socket, outcome);
        if (outcome === "stopped") {
            stopped += 1;
            options.log?.("info", `stopped an idle herdr-core server (${socket})`);
        }
    }
    return stopped;
}
