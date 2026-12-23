import { WebSocket, WebSocketServer } from "ws";
import { DICTATION_MAX_MS, DICTATION_SAMPLE_RATE, DICTATION_VERSION } from "../../../shared/dictation.ts";
import { refuseUpgrade, socketCredentials } from "../owner-socket.ts";
const FRAME_LIMIT = 32 * 1024;
const AUDIO_LIMIT = DICTATION_SAMPLE_RATE * 2 * DICTATION_MAX_MS / 1000;
const IDLE_TIMEOUT = 15_000;
const FINAL_TIMEOUT = 8_000;
const HANDSHAKE_TIMEOUT_MS = 10_000;
export class DictationStream {
    access;
    provider;
    limits;
    server = new WebSocketServer({ noServer: true, maxPayload: FRAME_LIMIT, perMessageDeflate: false });
    sessions = new Map();
    pendingUpgrades = 0;
    closed = false;
    constructor(access, provider, limits) {
        this.access = access;
        this.provider = provider;
        this.limits = limits;
    }
    handleUpgrade = (request, socket, head) => {
        socket.on("error", () => socket.destroy());
        try {
            if (this.closed || socket.destroyed)
                return refuseUpgrade(socket, 503);
            const credentials = socketCredentials(request, this.access);
            if (!credentials.ok)
                return refuseUpgrade(socket, credentials.status);
            const session = this.access.session(credentials.token);
            if (!session.ok)
                return refuseUpgrade(socket, session.status);
            const maxPerWorkspace = this.limits?.maxPerWorkspace ?? 4;
            const globalLimit = this.limits?.globalLimit;
            if (this.sessions.size + this.pendingUpgrades >= maxPerWorkspace)
                return refuseUpgrade(socket, 429);
            if (globalLimit && globalLimit.active >= globalLimit.max)
                return refuseUpgrade(socket, 429);
            this.pendingUpgrades++;
            if (globalLimit)
                globalLimit.active++;
            let released = false;
            let handedOff = false;
            const onSocketAbort = () => release();
            const handshakeTimer = setTimeout(() => {
                release();
                if (!socket.destroyed)
                    socket.destroy();
            }, HANDSHAKE_TIMEOUT_MS);
            handshakeTimer.unref();
            const release = () => {
                if (released)
                    return;
                released = true;
                clearTimeout(handshakeTimer);
                socket.off("close", onSocketAbort);
                socket.off("error", onSocketAbort);
                if (!handedOff)
                    this.pendingUpgrades = Math.max(0, this.pendingUpgrades - 1);
                if (globalLimit)
                    globalLimit.active = Math.max(0, globalLimit.active - 1);
            };
            socket.once("close", onSocketAbort);
            socket.once("error", onSocketAbort);
            try {
                this.server.handleUpgrade(request, socket, head, ws => {
                    clearTimeout(handshakeTimer);
                    socket.off("close", onSocketAbort);
                    socket.off("error", onSocketAbort);
                    if (released || this.closed) {
                        release();
                        ws.close();
                        return;
                    }
                    handedOff = true;
                    this.pendingUpgrades = Math.max(0, this.pendingUpgrades - 1);
                    this.attach(ws, session.sessionId, session.expiresAt, release);
                });
            }
            catch (error) {
                release();
                throw error;
            }
        }
        catch {
            refuseUpgrade(socket, 503);
        }
    };
    attach(ws, id, expiresAt, onRelease) {
        let phase = "new";
        let upstream;
        let received = 0;
        let reachedLimit = false;
        let deadline;
        const send = (event) => {
            if (ws.readyState === WebSocket.OPEN)
                ws.send(JSON.stringify(event));
        };
        const end = (code) => {
            if (phase === "closed")
                return;
            phase = "closed";
            onRelease();
            clearTimeout(deadline);
            clearTimeout(idle);
            clearTimeout(expiry);
            this.sessions.delete(ws);
            try {
                upstream?.close();
            }
            catch { /* Still release the client if the provider failed during teardown. */ }
            if (code)
                send({ type: "error", code });
            ws.close();
        };
        let idle = setTimeout(() => end("timeout"), IDLE_TIMEOUT).unref();
        // Logout/revocation closes the stream by session ID. Only a session that could expire during
        // this utterance needs a timer, even when the workspace login is good for several months.
        const remaining = expiresAt - Date.now();
        const expiry = remaining <= IDLE_TIMEOUT + DICTATION_MAX_MS + FINAL_TIMEOUT
            ? setTimeout(() => end("unauthorized"), remaining).unref() : undefined;
        const finish = () => {
            phase = "finishing";
            clearTimeout(deadline);
            clearTimeout(idle);
            if (!received) {
                send({ type: "transcript", text: "", final: true });
                return end();
            }
            idle = setTimeout(() => end("timeout"), FINAL_TIMEOUT).unref();
            upstream.finish();
        };
        const finishAtLimit = () => {
            if (phase !== "listening")
                return;
            reachedLimit = true;
            try {
                finish();
            }
            catch {
                end("failed");
            }
        };
        this.sessions.set(ws, { id, end });
        ws.on("close", () => end());
        ws.on("error", () => end());
        ws.on("message", (data, binary) => {
            if (phase === "closed")
                return;
            try {
                if (binary) {
                    // Frames already in flight at the five-minute cutoff must not discard the final result.
                    if (reachedLimit && phase === "finishing")
                        return;
                    if (!Buffer.isBuffer(data) || phase !== "listening" || !data.length || data.length % 2)
                        return end("invalid");
                    const accepted = data.subarray(0, AUDIO_LIMIT - received);
                    received += accepted.length;
                    idle.refresh();
                    upstream.write(accepted);
                    if (received === AUDIO_LIMIT)
                        finishAtLimit();
                    return;
                }
                if (!Buffer.isBuffer(data) || data.length > 256)
                    return end("invalid");
                let message;
                try {
                    message = JSON.parse(data.toString());
                }
                catch {
                    return end("invalid");
                }
                if (message?.type === "cancel")
                    return end();
                if (message?.type === "start" && message.version === DICTATION_VERSION && phase === "new") {
                    if (!this.provider)
                        return end("unavailable");
                    phase = "starting";
                    const opened = this.provider.open({
                        ready: () => {
                            if (phase !== "starting")
                                return;
                            phase = "listening";
                            idle.refresh();
                            deadline = setTimeout(finishAtLimit, DICTATION_MAX_MS).unref();
                            send({ type: "ready" });
                        },
                        transcript: (text, final) => {
                            if (phase !== "listening" && phase !== "finishing")
                                return;
                            send({ type: "transcript", text, final });
                            if (final)
                                end();
                        },
                        failed: () => end("failed"),
                    });
                    upstream = opened;
                    if (!this.sessions.has(ws))
                        opened.close();
                    return;
                }
                if (message?.type === "stop") {
                    if (phase === "listening")
                        return finish();
                    if (reachedLimit && phase === "finishing")
                        return;
                }
                end("invalid");
            }
            catch {
                end("failed");
            }
        });
    }
    closeSession(id) {
        for (const session of this.sessions.values())
            if (session.id === id)
                session.end("unauthorized");
    }
    close() {
        this.closed = true;
        for (const session of this.sessions.values())
            session.end();
        this.server.close();
    }
}
