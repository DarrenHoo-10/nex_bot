import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it } from "vitest";
import { COMPUTER_PREVIEW_PROTOCOL_VERSION, PREVIEW_MAX_FRAME_EDGE, PREVIEW_MAX_JPEG_BYTES, PREVIEW_MAX_SEQ, } from "../../shared/computer-preview.ts";
import { createPersonalApp } from "./index.ts";
import { canonical, hash, id, now } from "./store.ts";
const OWNER = "synthetic-devices-preview-owner";
function makeJpeg(width, height) {
    return Buffer.from([
        0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08,
        (height >> 8) & 0xff, height & 0xff,
        (width >> 8) & 0xff, width & 0xff,
        0x01, 0x01, 0x11, 0x00, 0xff, 0xd9,
    ]);
}
const cleanups = [];
afterEach(async () => {
    for (const fn of cleanups.splice(0).reverse())
        await fn();
});
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(read, what = "condition", ms = 5_000) {
    const end = Date.now() + ms;
    for (;;) {
        const value = read();
        if (value)
            return value;
        if (Date.now() > end)
            throw new Error("Timed out waiting for " + what);
        await wait(10);
    }
}
async function createApp() {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-devices-preview-"));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    const app = await createPersonalApp({
        dir: root,
        key: randomBytes(32),
        token: OWNER,
        identity: false,
        memoryRuntime: false,
        hostDevice: false,
    });
    cleanups.push(() => app.close());
    const api = async (route, data) => {
        const res = await fetch(app.origin + "/api/" + route, {
            headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" },
            ...(data ? { method: "POST", body: JSON.stringify(data) } : {}),
        });
        return { status: res.status, data: await res.json() };
    };
    return { app, api };
}
async function connectDevice(origin, api, opts) {
    const platform = opts.platform ?? "macos";
    const pair = (await api("devices", { name: opts.name, platform })).data;
    const ws = new WebSocket(origin.replace("http:", "ws:") + "/dcp/v1/connect", {
        headers: { Authorization: "Bearer " + pair.token },
    });
    cleanups.push(() => ws.terminate());
    const msgs = [];
    ws.on("message", (raw, isBinary) => {
        if (!isBinary)
            msgs.push(JSON.parse(raw.toString()));
    });
    const failed = new Promise((_, reject) => ws.on("error", reject));
    ws.on("open", () => {
        ws.send(JSON.stringify({
            type: "hello",
            policyVersion: 1,
            read: true,
            exec: true,
            computer: opts.computer ?? true,
            ...(opts.computerPreview !== undefined ? { computerPreview: opts.computerPreview } : {}),
            ...(opts.computerPreview === true && opts.computerPreviewVersion !== null
                ? { computerPreviewVersion: opts.computerPreviewVersion ?? COMPUTER_PREVIEW_PROTOCOL_VERSION }
                : typeof opts.computerPreviewVersion === "number"
                    ? { computerPreviewVersion: opts.computerPreviewVersion }
                    : {}),
            platform,
            identity: {
                hostname: opts.name,
                supported: ["device.info", "device.read", "device.list", "device.exec", "device.computer"],
            },
        }));
    });
    await Promise.race([until(() => msgs.find((m) => m.type === "bound"), "bound"), failed]);
    return {
        id: String(pair.deviceId),
        ws,
        msgs,
        send: (msg) => ws.send(JSON.stringify(msg)),
        close: () => ws.close(),
    };
}
function seedRunningTask(app, botName = "测试助手") {
    const existingConn = app.store.get("SELECT id FROM model_connections LIMIT 1");
    const connId = existingConn
        ? String(existingConn.id)
        : app.store.saveConnection({
            name: "Test Provider",
            provider: "openai",
            endpoint: "http://127.0.0.1:9999/v1",
            defaultModel: "test-model",
            apiKey: "synthetic-key",
        });
    const botId = app.store.createBot(botName);
    const convId = app.store.createConversation(botId, "测试会话");
    const taskId = app.store.accept(convId, "帮我点一下", id(), app.store.session);
    const runtimeId = String(app.store.get("SELECT id FROM runtime_sessions WHERE conversation_id=? AND status='active'", convId).id);
    const runId = id();
    app.store.insert("task_runs", {
        id: runId,
        task_id: taskId,
        ...app.store.scope(),
        conversation_id: convId,
        bot_id: botId,
        runtime_session_id: runtimeId,
        run_no: 1,
        worker_instance_id: "worker-test",
        model_connection_id: connId,
        model_connection_version: 1,
        model_id: "test-model",
        status: "active",
        started_at: now(),
    });
    app.store.run("UPDATE tasks SET status='running' WHERE id=?", taskId);
    return { botId, convId, taskId, runtimeId, runId };
}
function insertToolCall(app, ctx, opts) {
    const callId = id();
    const toolName = opts.toolName ?? "device.computer";
    const envelope = canonical({
        version: 1,
        callId,
        botId: ctx.botId,
        taskId: ctx.taskId,
        capability: toolName,
        targetId: opts.deviceId,
        arguments: opts.args,
    });
    const status = opts.status ?? "executing";
    const resultJson = status === "succeeded" || status === "failed" ? JSON.stringify({ ok: status === "succeeded" }) : null;
    app.store.insert("tool_calls", {
        id: callId,
        task_id: ctx.taskId,
        run_id: ctx.runId,
        ...app.store.scope(),
        conversation_id: ctx.convId,
        bot_id: ctx.botId,
        runtime_session_id: ctx.runtimeId,
        assistant_entry_id: "entry-" + callId,
        provider_tool_call_id: "prov-" + callId,
        tool_name: toolName,
        tool_version: "1",
        target_kind: "device",
        target_id: opts.deviceId,
        arguments_json: canonical(opts.args),
        canonical_envelope: envelope,
        argument_hash: hash(envelope),
        status,
        authorization_snapshot_json: JSON.stringify({ policyVersion: 1, localPolicyVersion: 1 }),
        result_json: resultJson,
        result_hash: resultJson ? hash(resultJson) : null,
        created_at: opts.createdAt ?? now(),
    });
    return app.store.get("SELECT * FROM tool_calls WHERE id=?", callId);
}
describe("devices.ts computer preview & cancel race", () => {
    it("drops frames and paused events from devices that did not declare computerPreview without disconnecting", async () => {
        const { app, api } = await createApp();
        const frames = [];
        const paused = [];
        const sink = {
            deviceOnline: () => undefined,
            deviceOffline: () => undefined,
            onFrame: (_deviceId, frame) => { frames.push(frame); },
            onPaused: (_deviceId, msg) => { paused.push(msg); },
            onStep: () => undefined,
        };
        app.gateway.computerPreview = sink;
        const dev = await connectDevice(app.origin, api, { name: "OldMac", computer: true });
        expect(app.gateway.supportsComputerPreview(dev.id)).toBe(false);
        expect(app.gateway.sendComputerPreview(dev.id, "stream-1", true)).toBe(false);
        dev.send({
            type: "computer.frame",
            streamId: "stream-1",
            seq: 1,
            callId: "call-1",
            capturedAt: Date.now(),
            window: { pid: 10, windowId: 20, app: "Notes", title: "Draft" },
            width: 640,
            height: 480,
            jpeg: Buffer.from("fake-jpeg").toString("base64"),
        });
        dev.send({
            type: "computer.preview.paused",
            streamId: "stream-1",
            reason: "no_window",
        });
        await until(() => app.gateway.droppedPreviewMessages >= 2, "dropped count");
        expect(app.gateway.droppedPreviewMessages).toBe(2);
        expect(frames).toHaveLength(0);
        expect(paused).toHaveLength(0);
        // Socket stays alive after dropping undeclared preview traffic.
        expect(dev.ws.readyState).toBe(WebSocket.OPEN);
        dev.send({
            type: "telemetry",
            metrics: { cpuPercent: 12, cpuCores: 8, memUsedBytes: 100, memTotalBytes: 1000, uptimeSec: 60 },
        });
        await until(() => app.gateway.telemetryOf(dev.id)?.cpuPercent === 12, "telemetry still works");
    });
    it("validates computer.frame and computer.preview.paused payloads, drops invalid/oversized without disconnecting, and forwards valid frames", async () => {
        const { app, api } = await createApp();
        const received = [];
        const pausedEvents = [];
        app.gateway.computerPreview = {
            deviceOnline: () => undefined,
            deviceOffline: () => undefined,
            onFrame: (deviceId, frame, jpegBytes) => { received.push({ deviceId, frame, bytes: jpegBytes }); },
            onPaused: (deviceId, msg) => { pausedEvents.push({ deviceId, msg }); },
            onStep: () => undefined,
        };
        const dev = await connectDevice(app.origin, api, { name: "PreviewMac", computer: true, computerPreview: true });
        expect(app.gateway.supportsComputerPreview(dev.id)).toBe(true);
        expect(app.gateway.sendComputerPreview(dev.id, "s-1", true)).toBe(true);
        await until(() => dev.msgs.find((m) => m.type === "computer.preview" && m.streamId === "s-1" && m.active === true), "preview control");
        // 1. Missing required field / bad type
        dev.send({ type: "computer.frame", streamId: "", seq: 1, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 2 }, width: 10, height: 10 });
        // 2. Negative seq
        dev.send({ type: "computer.frame", streamId: "s-1", seq: -1, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 2 }, width: 10, height: 10 });
        // 3. Invalid base64 characters
        dev.send({ type: "computer.frame", streamId: "s-1", seq: 1, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 2 }, width: 10, height: 10, jpeg: "not!valid*base64" });
        // 4. Oversized JPEG (> PREVIEW_MAX_JPEG_BYTES)
        const oversized = Buffer.alloc(PREVIEW_MAX_JPEG_BYTES + 1, 0xaa).toString("base64");
        dev.send({ type: "computer.frame", streamId: "s-1", seq: 2, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 2 }, width: 10, height: 10, jpeg: oversized });
        // 5. Invalid paused reason
        dev.send({ type: "computer.preview.paused", streamId: "s-1", reason: "made_up_reason" });
        // 6. seq exceeding u32
        dev.send({ type: "computer.frame", streamId: "s-1", seq: PREVIEW_MAX_SEQ + 1, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 2 }, width: 10, height: 10 });
        // 7. Fractional width / zero height / non-positive pid or windowId / pixel bomb / SOF mismatch
        dev.send({ type: "computer.frame", streamId: "s-1", seq: 1, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 2 }, width: 10.5, height: 10 });
        dev.send({ type: "computer.frame", streamId: "s-1", seq: 1, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 2 }, width: 10, height: 0 });
        dev.send({ type: "computer.frame", streamId: "s-1", seq: 1, callId: "c1", capturedAt: 1, window: { pid: 0, windowId: 2 }, width: 10, height: 10 });
        dev.send({ type: "computer.frame", streamId: "s-1", seq: 1, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 0 }, width: 10, height: 10 });
        dev.send({ type: "computer.frame", streamId: "s-1", seq: 1, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 2 }, width: PREVIEW_MAX_FRAME_EDGE, height: PREVIEW_MAX_FRAME_EDGE });
        dev.send({ type: "computer.frame", streamId: "s-1", seq: 1, callId: "c1", capturedAt: 1, window: { pid: 1, windowId: 2 }, width: 960, height: 540, jpeg: makeJpeg(320, 240).toString("base64") });
        // 8. Non-positive or fractional generation
        dev.send({ type: "computer.frame", streamId: "s-1", seq: 1, callId: "c1", generation: 0, capturedAt: 1, window: { pid: 1, windowId: 2 }, width: 10, height: 10 });
        dev.send({ type: "computer.preview.paused", streamId: "s-1", callId: "c1", generation: 1.5, reason: "no_window" });
        // Valid frame with JPEG whose SOF0 matches 960x540
        const jpegPayload = makeJpeg(960, 540);
        dev.send({
            type: "computer.frame",
            streamId: "s-1",
            seq: 3,
            callId: "c1",
            generation: 5,
            capturedAt: 123456,
            window: { pid: 42, windowId: 99, app: "Safari", title: "Docs" },
            width: 960,
            height: 540,
            jpeg: jpegPayload.toString("base64"),
        });
        // Valid tick without JPEG
        dev.send({
            type: "computer.frame",
            streamId: "s-1",
            seq: 4,
            callId: "c1",
            capturedAt: 123999,
            window: { pid: 42, windowId: 99, app: "Safari", title: "Docs" },
            width: 960,
            height: 540,
        });
        // Valid paused message
        dev.send({
            type: "computer.preview.paused",
            streamId: "s-1",
            callId: "c1",
            generation: 5,
            reason: "window_hidden",
        });
        await until(() => received.length === 2 && pausedEvents.length === 1, "valid preview events");
        expect(app.gateway.droppedPreviewMessages).toBe(14);
        expect(dev.ws.readyState).toBe(WebSocket.OPEN);
        expect(received[0].frame.seq).toBe(3);
        expect(received[0].frame.generation).toBe(5);
        expect(Buffer.from(received[0].bytes).equals(jpegPayload)).toBe(true);
        expect(received[1].frame.seq).toBe(4);
        expect(received[1].bytes).toBeUndefined();
        expect(pausedEvents[0].msg).toEqual({
            type: "computer.preview.paused",
            streamId: "s-1",
            callId: "c1",
            generation: 5,
            reason: "window_hidden",
        });
    });
    it("requires scope.computer and matching computerPreviewVersion in hello to enable computerPreview", async () => {
        const { app, api } = await createApp();
        const dev = await connectDevice(app.origin, api, { name: "NoComputerMac", computer: false, computerPreview: true });
        expect(app.gateway.supportsComputerPreview(dev.id)).toBe(false);
        expect(app.gateway.sendComputerPreview(dev.id, "s-no-comp", true)).toBe(false);
        // Legacy node reporting only boolean computerPreview without computerPreviewVersion is downgraded.
        const legacy = await connectDevice(app.origin, api, {
            name: "LegacyMac",
            computer: true,
            computerPreview: true,
            computerPreviewVersion: null,
        });
        expect(app.gateway.supportsComputerPreview(legacy.id)).toBe(false);
        expect(app.gateway.sendComputerPreview(legacy.id, "s-legacy", true)).toBe(false);
    });
    it("emits step hooks for running, done, failed, unknown, and cancel", async () => {
        const { app, api } = await createApp();
        const steps = [];
        const offlineDevices = [];
        app.gateway.computerPreview = {
            deviceOnline: () => undefined,
            deviceOffline: (deviceId) => { offlineDevices.push(deviceId); },
            onFrame: () => undefined,
            onPaused: () => undefined,
            onStep: (step) => { steps.push(step); },
        };
        const dev = await connectDevice(app.origin, api, { name: "StepMac", computer: true, computerPreview: true });
        const ctx = seedRunningTask(app);
        // 1. Succeeded call
        const args1 = { action: "device.computer", deviceId: dev.id, operation: "click", parameters: { x: 100, y: 200 } };
        const call1 = insertToolCall(app, ctx, { deviceId: dev.id, args: args1 });
        const exec1 = app.gateway.execute(call1, args1);
        const wire1 = await until(() => dev.msgs.find((m) => m.type === "call" && m.callId === call1.id), "call 1");
        expect(steps.at(-1)).toMatchObject({ taskId: ctx.taskId, deviceId: dev.id, callId: call1.id, status: "running" });
        const res1 = { text: "pid-events unverifiable", structured: { via: "pid-events", pointer: { x: 0.5, y: 1 } }, isError: false };
        dev.send({
            type: "result",
            callId: call1.id,
            argumentHash: wire1.argumentHash,
            resultHash: hash(JSON.stringify(res1)),
            result: res1,
            failed: false,
        });
        await exec1;
        expect(steps.at(-1)).toMatchObject({ taskId: ctx.taskId, deviceId: dev.id, callId: call1.id, status: "done", pointer: { x: 0.5, y: 1 } });
        // 2. Failed call
        const args2 = { action: "device.computer", deviceId: dev.id, operation: "type_text", parameters: { text: "hi" } };
        const call2 = insertToolCall(app, ctx, { deviceId: dev.id, args: args2 });
        const exec2 = app.gateway.execute(call2, args2);
        const wire2 = await until(() => dev.msgs.find((m) => m.type === "call" && m.callId === call2.id), "call 2");
        const res2 = { error: "permission denied", isError: true, structured: { pointer: { x: 0.5, y: 0.5 } } };
        dev.send({
            type: "result",
            callId: call2.id,
            argumentHash: wire2.argumentHash,
            resultHash: hash(JSON.stringify(res2)),
            result: res2,
            failed: true,
        });
        await exec2;
        expect(steps.at(-1)).toMatchObject({ taskId: ctx.taskId, deviceId: dev.id, callId: call2.id, status: "failed" });
        expect(steps.at(-1)?.pointer).toBeUndefined();
        // 3. Unknown call
        const args3 = { action: "device.computer", deviceId: dev.id, operation: "hotkey", parameters: { keys: ["cmd", "s"] } };
        const call3 = insertToolCall(app, ctx, { deviceId: dev.id, args: args3 });
        const exec3 = app.gateway.execute(call3, args3).catch(() => undefined);
        await until(() => dev.msgs.find((m) => m.type === "call" && m.callId === call3.id), "call 3");
        dev.send({ type: "unknown", callId: call3.id });
        await exec3;
        expect(steps.at(-1)).toMatchObject({ taskId: ctx.taskId, deviceId: dev.id, callId: call3.id, status: "unknown" });
        // Clear unknown status so we can dispatch a 4th call to test cancel + offline
        app.store.run("UPDATE device_calls SET status='failed', result_json='{}', result_hash=?, received_at=? WHERE id=?", hash("{}"), now(), call3.id);
        const args4 = { action: "device.computer", deviceId: dev.id, operation: "scroll", parameters: { dy: 3 } };
        const call4 = insertToolCall(app, ctx, { deviceId: dev.id, args: args4 });
        const exec4 = app.gateway.execute(call4, args4).catch(() => undefined);
        await until(() => dev.msgs.find((m) => m.type === "call" && m.callId === call4.id), "call 4");
        app.gateway.cancelTask(ctx.taskId);
        await exec4;
        expect(steps.at(-1)).toMatchObject({ taskId: ctx.taskId, deviceId: dev.id, callId: call4.id, status: "unknown" });
        dev.close();
        await until(() => offlineDevices.includes(dev.id), "deviceOffline hook");
    });
    it("prevents queued device.computer call from dispatching after task cancellation (executeNow cancel race)", async () => {
        const { app, api } = await createApp();
        const dev = await connectDevice(app.origin, api, { name: "RaceMac", computer: true, computerPreview: true });
        const ctx = seedRunningTask(app);
        const args1 = { action: "device.computer", deviceId: dev.id, operation: "get_window_state", parameters: {} };
        const call1 = insertToolCall(app, ctx, { deviceId: dev.id, args: args1 });
        const args2 = { action: "device.computer", deviceId: dev.id, operation: "click", parameters: { x: 10, y: 20 } };
        const call2 = insertToolCall(app, ctx, { deviceId: dev.id, args: args2 });
        // Queue both calls on the same device: call1 is dispatched immediately, call2 waits in per-device queue.
        const exec1 = app.gateway.execute(call1, args1);
        const exec2 = app.gateway.execute(call2, args2);
        await until(() => dev.msgs.find((m) => m.type === "call" && m.callId === call1.id), "call1 sent");
        expect(dev.msgs.filter((m) => m.type === "call")).toHaveLength(1);
        // Cancel task while call2 is still queued behind call1.
        app.runtime.cancel(ctx.taskId);
        await expect(exec1).rejects.toThrow();
        await expect(exec2).rejects.toThrow(/已停止/);
        // call2 must NEVER have been dispatched to the device or recorded in device_calls.
        expect(dev.msgs.filter((m) => m.type === "call" && m.callId === call2.id)).toHaveLength(0);
        expect(app.store.get("SELECT * FROM device_calls WHERE id=?", call2.id)).toBeUndefined();
    });
    it("exposes tasks[].computer_device_id in /api/state reflecting latest device.computer target", async () => {
        const { app, api } = await createApp();
        const devA = await connectDevice(app.origin, api, { name: "MacA", platform: "macos", computer: true, computerPreview: true });
        const devB = await connectDevice(app.origin, api, { name: "WinB", platform: "windows", computer: true, computerPreview: true });
        const ctx = seedRunningTask(app);
        const readTask = async (query = "") => {
            const state = (await api("state" + query)).data;
            return state.tasks.find((t) => t.id === ctx.taskId);
        };
        expect((await readTask())?.computer_device_id).toBeNull();
        expect((await readTask(`?view=workspace&page=chat&bot=${ctx.botId}`))?.computer_device_id).toBeNull();
        // Non-computer device call leaves computer_device_id null
        insertToolCall(app, ctx, {
            deviceId: devA.id,
            toolName: "device.exec",
            args: { action: "device.exec", deviceId: devA.id, command: "ls" },
            createdAt: 1000,
        });
        expect((await readTask())?.computer_device_id).toBeNull();
        // First device.computer call sets computer_device_id to devA
        insertToolCall(app, ctx, {
            deviceId: devA.id,
            args: { action: "device.computer", deviceId: devA.id, operation: "get_window_state" },
            createdAt: 2000,
        });
        expect((await readTask())?.computer_device_id).toBe(devA.id);
        expect((await readTask(`?view=workspace&page=chat&bot=${ctx.botId}`))?.computer_device_id).toBe(devA.id);
        // The chat-scoped state carries no devices[], so the name rides along with the id.
        expect((await readTask(`?view=workspace&page=chat&bot=${ctx.botId}`))?.computer_device_name).toBe("MacA");
        expect((await readTask(`?view=workspace&page=chat&bot=${ctx.botId}`))?.computer_device_platform).toBe("macos");
        // Later device.computer call on devB updates computer_device_id, name, and platform
        insertToolCall(app, ctx, {
            deviceId: devB.id,
            args: { action: "device.computer", deviceId: devB.id, operation: "click", parameters: { x: 1, y: 2 } },
            createdAt: 3000,
        });
        expect((await readTask())?.computer_device_id).toBe(devB.id);
        expect((await readTask())?.computer_device_name).toBe("WinB");
        expect((await readTask())?.computer_device_platform).toBe("windows");
        // Rejected calls are ignored by computer_device_id, name, and platform
        insertToolCall(app, ctx, {
            deviceId: devA.id,
            args: { action: "device.computer", deviceId: devA.id, operation: "click", parameters: { x: 3, y: 4 } },
            status: "rejected",
            createdAt: 4000,
        });
        expect((await readTask())?.computer_device_id).toBe(devB.id);
        expect((await readTask())?.computer_device_name).toBe("WinB");
        expect((await readTask())?.computer_device_platform).toBe("windows");
        // Non-existent target_id in latest non-rejected call yields null name/platform rather than mixing an older device
        insertToolCall(app, ctx, {
            deviceId: "bogus-device-id",
            args: { action: "device.computer", deviceId: "bogus-device-id", operation: "click", parameters: { x: 5, y: 6 } },
            status: "failed",
            createdAt: 5000,
        });
        expect((await readTask())?.computer_device_id).toBe("bogus-device-id");
        expect((await readTask())?.computer_device_name).toBeNull();
        expect((await readTask())?.computer_device_platform).toBeNull();
        // Task whose only device.computer call was rejected exposes null for all three fields
        const ctxRejected = seedRunningTask(app, "拒绝测试助手");
        insertToolCall(app, ctxRejected, {
            deviceId: devA.id,
            args: { action: "device.computer", deviceId: devA.id, operation: "click", parameters: { x: 1, y: 1 } },
            status: "rejected",
            createdAt: 6000,
        });
        const rejectedTask = (await api("state")).data.tasks.find((t) => t.id === ctxRejected.taskId);
        expect(rejectedTask?.computer_device_id).toBeNull();
        expect(rejectedTask?.computer_device_name).toBeNull();
        expect(rejectedTask?.computer_device_platform).toBeNull();
    });
});
