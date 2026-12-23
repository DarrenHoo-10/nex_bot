import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { WebSocket } from "ws";
import { PREVIEW_FRAME_INTERVAL_MS, PREVIEW_IDLE_STOP_MS, PREVIEW_MAX_BUFFERED_BYTES, PREVIEW_MAX_JPEG_BYTES, PREVIEW_TICK_MS, } from "../../shared/computer-preview.ts";
import { DeviceNode } from "./node.ts";
import { hash, now } from "./store.ts";
class FakeWebSocket {
    readyState = WebSocket.OPEN;
    bufferedAmount = 0;
    sent = [];
    send(data) {
        if (this.readyState !== WebSocket.OPEN)
            throw new Error("socket closed");
        this.sent.push(JSON.parse(data));
    }
    close() {
        this.readyState = WebSocket.CLOSED;
    }
    terminate() {
        this.readyState = WebSocket.CLOSED;
    }
}
const cleanups = [];
afterEach(async () => {
    vi.useRealTimers();
    for (const fn of cleanups.splice(0).reverse())
        await fn();
    vi.restoreAllMocks();
});
function createNodeFixture(options) {
    const dir = mkdtempSync(path.join(os.tmpdir(), "nexbot-node-preview-"));
    const store = {
        dir,
        get: () => undefined,
        run: () => ({ changes: 0, lastInsertRowid: 0 }),
        encrypt: (v) => v,
        decrypt: (v) => v,
    };
    const node = new DeviceNode(store, () => { }, false);
    cleanups.push(async () => {
        if (!node.stopping)
            await node.close();
        rmSync(dir, { recursive: true, force: true });
    });
    const ws = new FakeWebSocket();
    node.socket = ws;
    node.binding = { coreId: "core-1", deviceId: "dev-1", ownerId: "owner-1" };
    node.config = {
        origin: "http://127.0.0.1:4321",
        token: "dev-token",
        root: dir,
        exec: true,
        computer: options?.computerEnabled ?? true,
        policyVersion: 1,
    };
    const bindingId = "core-1:dev-1";
    node.journal
        .prepare("INSERT INTO node_bindings VALUES(?,?,?,?,?,NULL,'active',?)")
        .run(bindingId, "core-1", "dev-1", "owner-1", node.config.origin, now());
    node.journal
        .prepare("INSERT INTO local_grants VALUES(?,'shared',?,?,?,'active',?)")
        .run(bindingId, 1, JSON.stringify({ info: true, read: true, exec: true, computer: node.config.computer }), dir, now());
    const available = options?.computerAvailable ?? true;
    const previewSupported = options?.supportsPreview ?? true;
    node.computer.platform = "darwin";
    node.computer.available = () => available;
    node.computer.supportsPreview = () => previewSupported;
    const captureCalls = [];
    let captureHandler = (params) => {
        const frameHash = `hash-${params.pid}-${params.windowId}`;
        const unchanged = params.previousHash === frameHash;
        return {
            hash: frameHash,
            unchanged,
            width: 640,
            height: 480,
            frame: { x: 0, y: 0, width: 640, height: 480 },
            capturedAt: now(),
            ...(unchanged ? {} : { mimeType: "image/jpeg", jpeg: "ZmFrZWpwZWc=" }),
        };
    };
    node.computer.load = async () => ({
        supportsPreview: previewSupported,
        async callTool(name, argsJson) {
            const args = JSON.parse(argsJson);
            if (name === "get_window_state") {
                return {
                    text: "window ok",
                    images: [],
                    rawJson: "{}",
                    isError: false,
                    structuredJson: JSON.stringify({
                        snapshot_id: "s00000001",
                        app_name: args.window_id === 200 ? "Terminal" : "Safari",
                        window_title: args.window_id === 200 ? "zsh" : "Docs",
                    }),
                };
            }
            return { text: "ok", images: [], rawJson: "{}", isError: false };
        },
        ...(previewSupported
            ? {
                async captureFrame(params) {
                    captureCalls.push(params);
                    return await captureHandler(params);
                },
            }
            : {}),
        async listToolsJson() {
            return '{"tools":[]}';
        },
        async shutdown() { },
    });
    const seenCallIds = new Set();
    async function runComputerCall(callId, operation, parameters) {
        seenCallIds.add(callId);
        const envelope = JSON.stringify({
            callId,
            targetId: "dev-1",
            capability: "device.computer",
            arguments: { operation, parameters },
        });
        const ts = now();
        await node.message(ws, {
            type: "call",
            callId,
            canonicalEnvelope: envelope,
            argumentHash: hash(envelope),
            localPolicyVersion: 1,
            leaseSeq: 1,
            leaseMs: 10_000,
            leaseExpiresAt: ts + 10_000,
            deadlineAt: ts + 30_000,
        });
    }
    let controlVersion = 0;
    async function sendPreview(streamId, active, opts) {
        const allowed = opts && "allowedCallIds" in opts ? opts.allowedCallIds : Array.from(seenCallIds);
        const version = opts?.version ?? (active ? ++controlVersion : undefined);
        await node.message(ws, {
            type: "computer.preview",
            streamId,
            active,
            ...(version !== undefined ? { version } : {}),
            ...(allowed != null ? { allowedCallIds: allowed } : {}),
            ...(opts?.resync ? { resync: true } : {}),
        });
    }
    const frames = () => ws.sent.filter((m) => m.type === "computer.frame");
    const paused = () => ws.sent.filter((m) => m.type === "computer.preview.paused");
    return {
        node,
        ws,
        captureCalls,
        setCaptureHandler(fn) {
            captureHandler = fn;
        },
        runComputerCall,
        sendPreview,
        frames,
        paused,
    };
}
describe("DeviceNode computer preview streaming", () => {
    it("reports computerPreview in hello only when computer capability is enabled", () => {
        const supported = createNodeFixture({ computerEnabled: true, computerAvailable: true, supportsPreview: true });
        supported.node.sendHello();
        expect(supported.ws.sent.at(-1)).toMatchObject({
            type: "hello",
            computer: true,
            computerPreview: true,
            computerPreviewVersion: 1,
        });
        const cua = createNodeFixture({ computerEnabled: true, computerAvailable: true, supportsPreview: false });
        cua.node.sendHello();
        expect(cua.ws.sent.at(-1)).toMatchObject({
            type: "hello",
            computer: true,
            computerPreview: false,
        });
        const disabled = createNodeFixture({ computerEnabled: false, computerAvailable: true, supportsPreview: true });
        disabled.node.sendHello();
        const disabledHello = disabled.ws.sent.at(-1);
        expect(disabledHello).toMatchObject({ type: "hello", computer: false });
        expect("computerPreview" in disabledHello).toBe(false);
    });
    it("sends initial full frame with jpeg, ticks only at PREVIEW_TICK_MS when unchanged, and keeps frames out of node_calls", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-1", "get_window_state", { pid: 812, window_id: 3616 });
        let version = 1;
        f.setCaptureHandler((params) => {
            const h = `frame-v${version}`;
            const unchanged = params.previousHash === h;
            return {
                hash: h,
                unchanged,
                width: 800,
                height: 600,
                frame: { x: 10, y: 20, width: 800, height: 600 },
                capturedAt: now(),
                ...(unchanged ? {} : { mimeType: "image/jpeg", jpeg: `anBlZy12${version}` }),
            };
        });
        await f.sendPreview("stream-1", true);
        await vi.advanceTimersByTimeAsync(0);
        expect(f.frames()).toHaveLength(1);
        expect(f.frames()[0]).toEqual({
            type: "computer.frame",
            streamId: "stream-1",
            seq: 1,
            callId: "call-1",
            generation: 1,
            capturedAt: 1_700_000_000_000,
            window: { pid: 812, windowId: 3616, app: "Safari", title: "Docs" },
            width: 800,
            height: 600,
            jpeg: "anBlZy121",
        });
        // Advance just short of PREVIEW_TICK_MS: multiple captures happen, all unchanged, no messages sent.
        await vi.advanceTimersByTimeAsync(PREVIEW_TICK_MS - PREVIEW_FRAME_INTERVAL_MS);
        expect(f.captureCalls.length).toBeGreaterThan(2);
        expect(f.frames()).toHaveLength(1);
        // At PREVIEW_TICK_MS, send a liveness tick without jpeg.
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.frames()).toHaveLength(2);
        expect(f.frames()[1]).toMatchObject({
            type: "computer.frame",
            streamId: "stream-1",
            seq: 2,
            callId: "call-1",
            width: 800,
            height: 600,
        });
        expect("jpeg" in f.frames()[1]).toBe(false);
        // When content changes, immediately send a full frame with jpeg on next capture cycle.
        version = 2;
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.frames()).toHaveLength(3);
        expect(f.frames()[2]).toMatchObject({
            seq: 3,
            jpeg: "anBlZy122",
        });
        // Verify preview frames are never written to node_calls or tool results.
        const rows = f.node.journal.prepare("SELECT result_json FROM node_calls").all();
        expect(rows).toHaveLength(1);
        expect(rows[0].result_json).not.toContain("anBlZy12");
        const toolResult = f.ws.sent.find((m) => m.type === "result");
        expect(JSON.stringify(toolResult)).not.toContain("anBlZy12");
    });
    it("maps and deduplicates pause reasons, retries and sends a full frame upon recovery", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        // No window resolved yet → no_window, deduplicated across intervals.
        await f.sendPreview("stream-p", true);
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.paused()).toEqual([{ type: "computer.preview.paused", streamId: "stream-p", reason: "no_window" }]);
        // Desktop operation → desktop_scope, deduplicated.
        await f.sendPreview("stream-p", true, { allowedCallIds: ["call-desk", "call-win-1", "call-win-2", "call-win-3"] });
        await f.runComputerCall("call-desk", "get_desktop_state", {});
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.paused().map((m) => [m.reason, m.callId])).toEqual([
            ["no_window", undefined],
            ["desktop_scope", "call-desk"],
        ]);
        // window_not_found and window_owner_pid_mismatch each map to window_gone and permanently ban that generation.
        f.setCaptureHandler(() => {
            throw Object.assign(new Error("gone"), { code: "window_not_found" });
        });
        await f.runComputerCall("call-win-1", "get_window_state", { pid: 812, window_id: 100 });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.captureCalls).toHaveLength(1);
        f.setCaptureHandler(() => {
            throw Object.assign(new Error("owner"), { code: "window_owner_pid_mismatch" });
        });
        await f.runComputerCall("call-win-2", "get_window_state", { pid: 812, window_id: 100 });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.captureCalls).toHaveLength(2);
        // Non-terminal capture error codes deduplicate and retry until recovery.
        const errors = [
            Object.assign(new Error("hidden"), { code: "window_not_visible" }),
            Object.assign(new Error("locked"), { code: "screen_locked" }),
            Object.assign(new Error("denied"), { code: "permission_denied" }),
            Object.assign(new Error("other"), { code: "internal_error" }),
            new Error("plain error"), // also maps to capture_failed → deduplicated
            null, // recovered!
            Object.assign(new Error("hidden again"), { code: "window_not_visible" }), // re-emits after recovery
        ];
        let idx = 0;
        f.setCaptureHandler((params) => {
            const nextErr = idx < errors.length ? errors[idx++] : errors[errors.length - 1];
            if (nextErr)
                throw nextErr;
            const unchanged = params.previousHash === "same-hash";
            return {
                hash: "same-hash",
                unchanged,
                width: 640,
                height: 480,
                frame: { x: 0, y: 0, width: 640, height: 480 },
                capturedAt: now(),
                ...(unchanged ? {} : { mimeType: "image/jpeg", jpeg: "cmVjb3ZlcmVk" }),
            };
        });
        await f.runComputerCall("call-win-3", "get_window_state", { pid: 812, window_id: 100 });
        await vi.advanceTimersByTimeAsync(0);
        for (let i = 1; i < errors.length; i++) {
            await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        }
        expect(f.paused().map((m) => m.reason)).toEqual([
            "no_window",
            "desktop_scope",
            "window_gone",
            "window_gone",
            "window_hidden",
            "screen_locked",
            "permission",
            "capture_failed",
            "window_hidden",
        ]);
        // On recovery, previousHash was cleared so a full frame with jpeg was sent.
        expect(f.frames()).toHaveLength(1);
        expect(f.frames()[0]).toMatchObject({ callId: "call-win-3", jpeg: "cmVjb3ZlcmVk", seq: 1 });
    });
    it("clears previous_hash and forces a full frame when callId or windowId changes", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-1", "get_window_state", { pid: 812, window_id: 100 });
        f.setCaptureHandler((params) => {
            // Return identical hash even across targets to prove previousHash was cleared by Node.
            const unchanged = params.previousHash === "const-hash";
            return {
                hash: "const-hash",
                unchanged,
                width: 640,
                height: 480,
                frame: { x: 0, y: 0, width: 640, height: 480 },
                capturedAt: now(),
                ...(unchanged ? {} : { mimeType: "image/jpeg", jpeg: "ZnVsbC1mcmFtZQ==" }),
            };
        });
        await f.sendPreview("stream-switch", true, { allowedCallIds: ["call-1", "call-2", "call-3"] });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.frames()).toHaveLength(1);
        expect(f.frames()[0]).toMatchObject({ callId: "call-1", seq: 1, jpeg: "ZnVsbC1mcmFtZQ==" });
        // Next cycle on same target sends previousHash → unchanged, no frame sent yet.
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.captureCalls.at(-1)?.previousHash).toBe("const-hash");
        expect(f.frames()).toHaveLength(1);
        // Same window, new callId → clears previousHash and sends a full frame.
        const beforeCall2 = f.captureCalls.length;
        await f.runComputerCall("call-2", "click", { pid: 812, window_id: 100, x: 5, y: 5 });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.captureCalls[beforeCall2]?.previousHash).toBeUndefined();
        expect(f.frames()).toHaveLength(2);
        expect(f.frames()[1]).toMatchObject({
            callId: "call-2",
            seq: 2,
            window: { pid: 812, windowId: 100, app: "Safari", title: "Docs" },
            jpeg: "ZnVsbC1mcmFtZQ==",
        });
        // Different windowId → clears previousHash and sends a full frame.
        const beforeCall3 = f.captureCalls.length;
        await f.runComputerCall("call-3", "get_window_state", { pid: 812, window_id: 200 });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.captureCalls[beforeCall3]?.previousHash).toBeUndefined();
        expect(f.frames()).toHaveLength(3);
        expect(f.frames()[2]).toMatchObject({
            callId: "call-3",
            seq: 3,
            window: { pid: 812, windowId: 200, app: "Terminal", title: "zsh" },
            jpeg: "ZnVsbC1mcmFtZQ==",
        });
    });
    it("renews on keepalive for the same streamId and stops automatically after PREVIEW_IDLE_STOP_MS", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-1", "get_window_state", { pid: 812, window_id: 100 });
        await f.sendPreview("stream-k", true);
        await vi.advanceTimersByTimeAsync(0);
        expect(f.frames()).toHaveLength(1);
        // Renew at 20s; stream must keep running past the original 30s deadline without resetting seq.
        await vi.advanceTimersByTimeAsync(20_000);
        await f.sendPreview("stream-k", true);
        await vi.advanceTimersByTimeAsync(15_000);
        const countAfter35s = f.frames().length;
        expect(countAfter35s).toBeGreaterThan(2);
        expect(f.frames().map((m) => m.seq)).toEqual(Array.from({ length: countAfter35s }, (_, i) => i + 1));
        // Let 15s more pass (total 30s since last keepalive at 20s) → idle timer stops the stream.
        await vi.advanceTimersByTimeAsync(PREVIEW_IDLE_STOP_MS - 15_000);
        const capturesAtStop = f.captureCalls.length;
        const framesAtStop = f.frames().length;
        await vi.advanceTimersByTimeAsync(PREVIEW_TICK_MS * 3);
        expect(f.captureCalls.length).toBe(capturesAtStop);
        expect(f.frames().length).toBe(framesAtStop);
    });
    it("stops on active:false, replaces old stream on new streamId, and allows at most one in-flight capture", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-1", "get_window_state", { pid: 812, window_id: 100 });
        let inFlight = 0;
        let maxInFlight = 0;
        let releaseFirst;
        let firstPending = true;
        f.setCaptureHandler(async (params) => {
            inFlight++;
            maxInFlight = Math.max(maxInFlight, inFlight);
            try {
                if (firstPending) {
                    firstPending = false;
                    await new Promise((resolve) => {
                        releaseFirst = resolve;
                        params.signal?.addEventListener("abort", () => resolve(), { once: true });
                    });
                }
                return {
                    hash: `h-${f.captureCalls.length}`,
                    unchanged: false,
                    width: 640,
                    height: 480,
                    frame: { x: 0, y: 0, width: 640, height: 480 },
                    capturedAt: now(),
                    mimeType: "image/jpeg",
                    jpeg: "ZmFrZQ==",
                };
            }
            finally {
                inFlight--;
            }
        });
        await f.sendPreview("s1", true);
        // Advance well past multiple frame intervals while first capture is still in flight.
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 4);
        expect(f.captureCalls).toHaveLength(1);
        expect(maxInFlight).toBe(1);
        // Replacing with a new streamId aborts s1 and starts s2 cleanly from seq 1.
        await f.sendPreview("s2", true);
        await vi.advanceTimersByTimeAsync(0);
        expect(maxInFlight).toBe(1);
        expect(f.frames().some((m) => m.streamId === "s1")).toBe(false);
        expect(f.frames().filter((m) => m.streamId === "s2")).toHaveLength(1);
        expect(f.frames()[0].seq).toBe(1);
        // Mismatched active:false does not stop s2.
        await f.sendPreview("s1", false);
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.frames().filter((m) => m.streamId === "s2")).toHaveLength(2);
        // Matching active:false stops s2 permanently.
        await f.sendPreview("s2", false);
        const framesAtStop = f.frames().length;
        const capturesAtStop = f.captureCalls.length;
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 5);
        expect(f.frames().length).toBe(framesAtStop);
        expect(f.captureCalls.length).toBe(capturesAtStop);
        releaseFirst();
    });
    it("skips capture when bufferedAmount exceeds PREVIEW_MAX_BUFFERED_BYTES and drops oversized JPEGs", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-1", "get_window_state", { pid: 812, window_id: 100 });
        // Backpressure: bufferedAmount too high skips capture entirely.
        f.ws.bufferedAmount = PREVIEW_MAX_BUFFERED_BYTES + 1;
        await f.sendPreview("stream-bp", true);
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.captureCalls).toHaveLength(0);
        expect(f.frames()).toHaveLength(0);
        // Once buffer drains, oversized JPEG (> PREVIEW_MAX_JPEG_BYTES) is dropped without advancing seq or previousHash.
        f.ws.bufferedAmount = 0;
        const hugeBase64 = Buffer.alloc(PREVIEW_MAX_JPEG_BYTES + 16, 0xaa).toString("base64");
        let oversized = true;
        f.setCaptureHandler((params) => ({
            hash: oversized ? "huge-hash" : "small-hash",
            unchanged: !oversized && params.previousHash === "small-hash",
            width: 640,
            height: 480,
            frame: { x: 0, y: 0, width: 640, height: 480 },
            capturedAt: now(),
            mimeType: "image/jpeg",
            jpeg: oversized ? hugeBase64 : "c21hbGw=",
        }));
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.captureCalls).toHaveLength(1);
        expect(f.frames()).toHaveLength(0);
        // Next normal-sized frame sends with seq: 1 and previousHash still undefined.
        oversized = false;
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.captureCalls[1].previousHash).toBeUndefined();
        expect(f.frames()).toHaveLength(1);
        expect(f.frames()[0]).toMatchObject({ seq: 1, jpeg: "c21hbGw=" });
        // If bufferedAmount spikes while capture is in flight, drop frame without advancing previousHash.
        let spike = true;
        f.setCaptureHandler((params) => {
            if (spike) {
                f.ws.bufferedAmount = PREVIEW_MAX_BUFFERED_BYTES + 1;
                spike = false;
            }
            const unchanged = params.previousHash === "after-spike";
            return {
                hash: "after-spike",
                unchanged,
                width: 640,
                height: 480,
                frame: { x: 0, y: 0, width: 640, height: 480 },
                capturedAt: now(),
                ...(unchanged ? {} : { mimeType: "image/jpeg", jpeg: "YWZ0ZXItc3Bpa2U=" }),
            };
        });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.frames()).toHaveLength(1);
        f.ws.bufferedAmount = 0;
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.captureCalls.at(-1)?.previousHash).toBe("small-hash");
        expect(f.frames()).toHaveLength(2);
        expect(f.frames()[1]).toMatchObject({ seq: 2, jpeg: "YWZ0ZXItc3Bpa2U=" });
    });
    it("stops streaming immediately when DCP closes or DeviceNode closes and ignores preview on unsupported drivers", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-1", "get_window_state", { pid: 812, window_id: 100 });
        await f.sendPreview("stream-close", true);
        await vi.advanceTimersByTimeAsync(0);
        expect(f.frames()).toHaveLength(1);
        // DCP socket closes without node.close(): next cycle sees closed socket and stops.
        f.ws.close();
        const capturesAtWsClose = f.captureCalls.length;
        const framesAtWsClose = f.frames().length;
        await vi.advanceTimersByTimeAsync(PREVIEW_TICK_MS * 2);
        expect(f.captureCalls.length).toBe(capturesAtWsClose);
        expect(f.frames().length).toBe(framesAtWsClose);
        // Restart on a fresh open socket, then stop via node.close().
        const ws2 = new FakeWebSocket();
        f.node.socket = ws2;
        await f.node.message(ws2, { type: "computer.preview", streamId: "stream-close-2", active: true, version: 1, allowedCallIds: ["call-1"] });
        await vi.advanceTimersByTimeAsync(0);
        expect(ws2.sent.filter((m) => m.type === "computer.frame")).toHaveLength(1);
        await f.node.close();
        const capturesAtNodeClose = f.captureCalls.length;
        await vi.advanceTimersByTimeAsync(PREVIEW_TICK_MS * 2);
        expect(f.captureCalls.length).toBe(capturesAtNodeClose);
        expect(ws2.sent.filter((m) => m.type === "computer.frame")).toHaveLength(1);
        // Unsupported driver (e.g. cua) ignores computer.preview start requests.
        const cua = createNodeFixture({ supportsPreview: false });
        await cua.runComputerCall("call-cua", "get_window_state", { pid: 812, window_id: 100 });
        await cua.sendPreview("stream-cua", true);
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 3);
        expect(cua.frames()).toHaveLength(0);
        expect(cua.paused()).toHaveLength(0);
    });
    it("resends hello immediately when supportsPreview changes after computer execution (e.g. fallback to cua)", async () => {
        const f = createNodeFixture({ computerEnabled: true, computerAvailable: true, supportsPreview: true });
        let previewCap = true;
        f.node.computer.supportsPreview = () => previewCap;
        const origLoad = f.node.computer.load.bind(f.node.computer);
        f.node.computer.load = async () => {
            // Simulate first loadDriver() failing NexComputer and falling back to cua.
            previewCap = false;
            return origLoad();
        };
        f.node.sendHello();
        const hellosBefore = f.ws.sent.filter((m) => m.type === "hello");
        expect(hellosBefore).toHaveLength(1);
        expect(hellosBefore[0]).toMatchObject({ computer: true, computerPreview: true });
        await f.runComputerCall("call-fallback", "get_window_state", { pid: 812, window_id: 100 });
        const hellosAfter = f.ws.sent.filter((m) => m.type === "hello");
        expect(hellosAfter).toHaveLength(2);
        expect(hellosAfter[1]).toMatchObject({ computer: true, computerPreview: false });
        // Subsequent calls with unchanged capability do not spam hello.
        await f.runComputerCall("call-second", "get_window_state", { pid: 812, window_id: 100 });
        expect(f.ws.sent.filter((m) => m.type === "hello")).toHaveLength(2);
    });
    it("deduplicates pause events by (reason, callId) so a new task/callId re-emits the same pause reason", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-task-1", "get_window_state", { pid: 812, window_id: 100 });
        f.setCaptureHandler(() => {
            throw Object.assign(new Error("locked"), { code: "screen_locked" });
        });
        await f.sendPreview("stream-dedup", true, { allowedCallIds: ["call-task-1", "call-task-2", "call-desk-1", "call-desk-2"] });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.paused()).toEqual([
            { type: "computer.preview.paused", streamId: "stream-dedup", callId: "call-task-1", reason: "screen_locked" },
        ]);
        // Task 2 updates previewTarget with a new callId while the screen is still locked.
        await f.runComputerCall("call-task-2", "get_window_state", { pid: 812, window_id: 100 });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.paused()).toEqual([
            { type: "computer.preview.paused", streamId: "stream-dedup", callId: "call-task-1", reason: "screen_locked" },
            { type: "computer.preview.paused", streamId: "stream-dedup", callId: "call-task-2", reason: "screen_locked" },
        ]);
        // Same applies to consecutive desktop_scope calls with different callIds.
        await f.runComputerCall("call-desk-1", "get_desktop_state", {});
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        await f.runComputerCall("call-desk-2", "get_desktop_state", {});
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.paused().slice(2)).toEqual([
            { type: "computer.preview.paused", streamId: "stream-dedup", callId: "call-desk-1", reason: "desktop_scope" },
            { type: "computer.preview.paused", streamId: "stream-dedup", callId: "call-desk-2", reason: "desktop_scope" },
        ]);
    });
    it("enforces versioned allowedCallIds, aborts in-flight captures on revocation or target switch, and resyncs stationary/locked state", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-B", "get_window_state", { pid: 812, window_id: 200 });
        // Omitted allowedCallIds fails closed (never captures).
        await f.sendPreview("stream-auth", true, { version: 1, allowedCallIds: null });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.captureCalls).toHaveLength(0);
        expect(f.frames()).toHaveLength(0);
        // Only call-A is watched while device's latest target is call-B -> must NOT capture call-B.
        await f.sendPreview("stream-auth", true, { version: 2, allowedCallIds: ["call-A"] });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.captureCalls).toHaveLength(0);
        // Allow call-B -> starts slow capture; revoke call-B mid-flight -> aborts and discards result.
        let aborted = false;
        let release;
        let hold = true;
        let locked = false;
        f.setCaptureHandler(async (params) => {
            if (locked)
                throw Object.assign(new Error("locked"), { code: "screen_locked" });
            if (hold) {
                hold = false;
                await new Promise((resolve) => {
                    release = resolve;
                    params.signal?.addEventListener("abort", () => { aborted = true; resolve(); }, { once: true });
                });
            }
            const unchanged = params.previousHash === "static-hash";
            return {
                hash: "static-hash",
                unchanged,
                width: 640,
                height: 480,
                frame: { x: 0, y: 0, width: 640, height: 480 },
                capturedAt: now(),
                ...(unchanged ? {} : { mimeType: "image/jpeg", jpeg: "c3RhdGlj" }),
            };
        });
        await f.sendPreview("stream-auth", true, { version: 3, allowedCallIds: ["call-A", "call-B"] });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.captureCalls).toHaveLength(1);
        // Stale version 2 is ignored while version 4 revokes call-B and aborts in-flight capture.
        await f.sendPreview("stream-auth", true, { version: 4, allowedCallIds: ["call-A"] });
        release();
        await vi.advanceTimersByTimeAsync(0);
        expect(aborted).toBe(true);
        expect(f.frames()).toHaveLength(0);
        // Stale version 3 re-adding call-B must be ignored.
        await f.sendPreview("stream-auth", true, { version: 3, allowedCallIds: ["call-B"] });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.frames()).toHaveLength(0);
        // Re-allow call-B with version 5 -> sends full frame once; resync:true with version 6 resends full frame even though static.
        await f.sendPreview("stream-auth", true, { version: 5, allowedCallIds: ["call-B"] });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.frames()).toHaveLength(1);
        expect(f.frames()[0].jpeg).toBe("c3RhdGlj");
        await f.sendPreview("stream-auth", true, { version: 6, allowedCallIds: ["call-B"], resync: true });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.frames()).toHaveLength(2);
        expect(f.frames()[1].jpeg).toBe("c3RhdGlj");
        // Lock screen -> paused emitted once; resync:true with version 7 re-emits screen_locked for late joiner.
        locked = true;
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.paused().filter((p) => p.reason === "screen_locked")).toHaveLength(1);
        await f.sendPreview("stream-auth", true, { version: 7, allowedCallIds: ["call-B"], resync: true });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.paused().filter((p) => p.reason === "screen_locked")).toHaveLength(2);
        // Same-version control with a modified allowedCallIds set MUST be ignored (no widening).
        await f.sendPreview("stream-auth", true, { version: 7, allowedCallIds: ["call-A", "call-B", "call-C"] });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        // Stopping or revoking the active target invokes releasePreviewSession, even when idle.
        let releases = 0;
        f.node.computer.releasePreviewSession = async () => { releases += 1; return { released: true, invalidated: false }; };
        await f.sendPreview("stream-auth", true, { version: 8, allowedCallIds: [] });
        expect(releases).toBeGreaterThanOrEqual(1);
        const beforeStop = releases;
        await f.sendPreview("stream-auth", true, { version: 9, allowedCallIds: ["call-B"] });
        // Malformed active control (invalid version 0) stops and releases instead of keeping stale auth.
        await f.node.message(f.ws, { type: "computer.preview", streamId: "stream-auth", active: true, version: 0, allowedCallIds: ["call-B"] });
        expect(releases).toBeGreaterThan(beforeStop);
    });
    it("does not busy-loop at 0ms under backpressure while resyncPending is true", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-bp", "get_window_state", { pid: 812, window_id: 100 });
        f.ws.bufferedAmount = PREVIEW_MAX_BUFFERED_BYTES + 1;
        await f.sendPreview("stream-resync-bp", true, { version: 1, allowedCallIds: ["call-bp"], resync: true });
        // Advancing past several intervals should not hang or trigger captures while backpressured.
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 3);
        expect(f.captureCalls).toHaveLength(0);
        f.ws.bufferedAmount = 0;
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.captureCalls).toHaveLength(1);
        expect(f.frames()).toHaveLength(1);
    });
    it("keeps an invalidated previewGeneration blocked across stream restarts until a newer target is confirmed", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-g1", "get_window_state", { pid: 812, window_id: 100 });
        let failFirst = true;
        f.setCaptureHandler(() => {
            if (failFirst) {
                failFirst = false;
                throw Object.assign(new Error("gone"), { code: "window_not_found" });
            }
            return {
                hash: "h-new",
                unchanged: false,
                width: 640,
                height: 480,
                frame: { x: 0, y: 0, width: 640, height: 480 },
                capturedAt: now(),
                mimeType: "image/jpeg",
                jpeg: "bmV3",
            };
        });
        await f.sendPreview("stream-g1", true, { version: 1, allowedCallIds: ["call-g1", "call-g2"] });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.captureCalls).toHaveLength(1);
        expect(f.paused().at(-1)).toMatchObject({ reason: "window_gone", callId: "call-g1" });
        // Even if the stream/helper restarts with resync, the invalidated generation stays blocked.
        await f.sendPreview("stream-g1", false);
        await f.sendPreview("stream-g2", true, { version: 1, allowedCallIds: ["call-g1", "call-g2"], resync: true });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(f.captureCalls).toHaveLength(1);
        expect(f.frames()).toHaveLength(0);
        // Confirming a newer generation resumes capture cleanly.
        await f.runComputerCall("call-g2", "get_window_state", { pid: 812, window_id: 100 });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.captureCalls).toHaveLength(2);
        expect(f.frames()).toHaveLength(1);
        expect(f.frames()[0]).toMatchObject({ callId: "call-g2", jpeg: "bmV3" });
    });
    it("queues revoked callId no_window pause under backpressure and flushes it once drained", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        await f.runComputerCall("call-rev", "get_window_state", { pid: 812, window_id: 100 });
        await f.sendPreview("stream-rev", true, { version: 1, allowedCallIds: ["call-rev"] });
        await vi.advanceTimersByTimeAsync(0);
        expect(f.frames()).toHaveLength(1);
        f.ws.bufferedAmount = PREVIEW_MAX_BUFFERED_BYTES + 1;
        f.node.computer.clearPreviewTarget();
        expect(f.paused()).toHaveLength(0);
        f.ws.bufferedAmount = 0;
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS);
        expect(f.paused()[0]).toEqual({
            type: "computer.preview.paused",
            streamId: "stream-rev",
            callId: "call-rev",
            generation: 2,
            reason: "no_window",
        });
    });
    it("blocks recapturing the same generation on Windows after release reports invalidated or the helper drops", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        f.node.computer.platform = "win32";
        let supported = true;
        f.node.computer.supportsPreview = () => supported;
        let nextRelease = { released: true, invalidated: false };
        let winCaptures = 0;
        f.node.computer.releasePreviewSession = async () => nextRelease;
        f.node.computer.capturePreviewFrame = async () => {
            winCaptures += 1;
            return {
                hash: `h-${winCaptures}`,
                unchanged: false,
                width: 640,
                height: 480,
                frame: { x: 0, y: 0, width: 640, height: 480 },
                capturedAt: now(),
                mimeType: "image/jpeg",
                jpeg: "b2s=",
            };
        };
        f.node.sendHello();
        // 1. Window closed while idle/stopping: release confirms released:true with invalidated:true.
        await f.runComputerCall("w1", "get_window_state", { pid: 812, window_id: 100 });
        await f.sendPreview("sw1", true, { version: 1, allowedCallIds: ["w1", "w2", "w3"] });
        await vi.advanceTimersByTimeAsync(0);
        expect(winCaptures).toBe(1);
        nextRelease = { released: true, invalidated: true };
        await f.sendPreview("sw1", false);
        await vi.advanceTimersByTimeAsync(0);
        nextRelease = { released: true, invalidated: false };
        await f.sendPreview("sw2", true, { version: 1, allowedCallIds: ["w1", "w2", "w3"], resync: true });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(winCaptures).toBe(1);
        expect(f.paused().at(-1)).toMatchObject({ reason: "window_gone", callId: "w1" });
        // 2. Helper crashes/recycles (onCapabilityChange(false)): same generation stays blocked after reprobe.
        await f.runComputerCall("w2", "get_window_state", { pid: 812, window_id: 100 });
        await vi.advanceTimersByTimeAsync(0);
        expect(winCaptures).toBe(2);
        supported = false;
        f.node.computer.onCapabilityChange?.(false);
        await vi.advanceTimersByTimeAsync(0);
        supported = true;
        f.node.computer.onCapabilityChange?.(true);
        await f.sendPreview("sw3", true, { version: 1, allowedCallIds: ["w1", "w2", "w3"], resync: true });
        await vi.advanceTimersByTimeAsync(PREVIEW_FRAME_INTERVAL_MS * 2);
        expect(winCaptures).toBe(2);
        expect(f.paused().at(-1)).toMatchObject({ reason: "window_gone", callId: "w2" });
        // 3. New confirmed target advances generation and resumes capture.
        await f.runComputerCall("w3", "get_window_state", { pid: 812, window_id: 100 });
        await vi.advanceTimersByTimeAsync(0);
        expect(winCaptures).toBe(3);
        expect(f.frames().at(-1)).toMatchObject({ callId: "w3", generation: 3 });
    });
    it("does not invalidate a newly confirmed target B when repeated release calls keep reporting prior target A invalidated", async () => {
        vi.useFakeTimers();
        vi.setSystemTime(1_700_000_000_000);
        const f = createNodeFixture();
        f.node.computer.platform = "win32";
        let helperInvalidated = false;
        let releaseCalls = 0;
        let winCaptures = 0;
        f.node.computer.releasePreviewSession = async () => {
            releaseCalls += 1;
            return { released: true, invalidated: helperInvalidated };
        };
        f.node.computer.capturePreviewFrame = async () => {
            helperInvalidated = false;
            winCaptures += 1;
            return {
                hash: `h-${winCaptures}`,
                unchanged: false,
                width: 640,
                height: 480,
                frame: { x: 0, y: 0, width: 640, height: 480 },
                capturedAt: now(),
                mimeType: "image/jpeg",
                jpeg: "b2s=",
            };
        };
        await f.runComputerCall("call-A", "get_window_state", { pid: 812, window_id: 100 });
        await f.sendPreview("s-a", true, { version: 1, allowedCallIds: ["call-A", "call-B"] });
        await vi.advanceTimersByTimeAsync(0);
        expect(winCaptures).toBe(1);
        const releaseBaseline = releaseCalls;
        // Target A closes on stop; helper keeps reporting invalidated:true on repeated release until the next capture.
        helperInvalidated = true;
        await f.sendPreview("s-a", false);
        await vi.advanceTimersByTimeAsync(0);
        expect(releaseCalls).toBe(releaseBaseline + 1);
        // Confirm target B while stopped, then start a new stream (which triggers stopPreview() -> another release).
        await f.runComputerCall("call-B", "get_window_state", { pid: 812, window_id: 200 });
        await f.sendPreview("s-b", true, { version: 1, allowedCallIds: ["call-A", "call-B"] });
        await vi.advanceTimersByTimeAsync(0);
        expect(releaseCalls).toBe(releaseBaseline + 2);
        expect(winCaptures).toBe(2);
        expect(f.frames().at(-1)).toMatchObject({ callId: "call-B", generation: 2 });
        expect(f.paused().some((p) => p.reason === "window_gone" && p.callId === "call-B")).toBe(false);
    });
});
