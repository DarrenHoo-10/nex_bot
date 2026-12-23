import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import os from "node:os";
import path from "node:path";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it } from "vitest";
import { COMPUTER_PREVIEW_PROTOCOL_VERSION, COMPUTER_STREAM_PATH, PREVIEW_MAX_BUFFERED_BYTES, PREVIEW_STEP_HISTORY, decodeViewerFrame, } from "../../shared/computer-preview.ts";
import { summarizeComputerCall } from "./agents.ts";
import { createPersonalApp } from "./index.ts";
import { canonical, hash, id, now } from "./store.ts";
import { startFakeIdentity } from "./testing/fake-identity.ts";
import { createWorkspaceService } from "./workspaces.ts";
const OWNER = "synthetic-preview-owner";
function makeJpeg(width, height, tag = 0) {
    return Buffer.from([
        0xff, 0xd8,
        0xff, 0xfe, 0x00, 0x04, (tag >> 8) & 0xff, tag & 0xff, // COM marker to distinguish frames
        0xff, 0xc0, 0x00, 0x0b, 0x08,
        (height >> 8) & 0xff, height & 0xff,
        (width >> 8) & 0xff, width & 0xff,
        0x01, 0x01, 0x11, 0x00,
        0xff, 0xd9,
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
function tempDir(prefix) {
    const root = mkdtempSync(path.join(os.tmpdir(), prefix));
    cleanups.push(() => rmSync(root, { recursive: true, force: true }));
    return root;
}
async function createFixture(previewOpts) {
    const root = tempDir("nex-comp-preview-");
    const app = await createPersonalApp({
        dir: root,
        key: randomBytes(32),
        token: OWNER,
        identity: false,
        memoryRuntime: false,
        hostDevice: false,
        computerPreview: previewOpts,
    });
    cleanups.push(() => app.close());
    const api = async (route, data, token = OWNER) => {
        const res = await fetch(app.origin + "/api/" + route, {
            headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
            ...(data ? { method: "POST", body: JSON.stringify(data) } : {}),
        });
        return { status: res.status, data: await res.json() };
    };
    const login = async (name) => {
        const invite = (await api("clients/invite", { name })).data;
        const res = await fetch(app.origin + "/api/client/login", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ code: invite.code, name }),
        });
        return await res.json();
    };
    return { app, api, login, origin: app.origin };
}
async function connectDevice(origin, api, opts) {
    const platform = opts.platform ?? "macos";
    const pair = (await api("devices", { name: opts.name, platform }, opts.token)).data;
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
        previewControls: () => msgs.filter((m) => m.type === "computer.preview"),
        close: () => ws.close(),
    };
}
function viewerHeaders(origin, opts) {
    const headers = {};
    if (opts.bearer !== undefined)
        headers.Authorization = "Bearer " + opts.bearer;
    if (opts.cookie !== undefined)
        headers.Cookie = "nex=" + opts.cookie;
    if (opts.origin !== null && opts.origin !== undefined)
        headers.Origin = opts.origin;
    if (opts.cookie !== undefined && opts.origin === undefined)
        headers.Origin = origin;
    if (opts.host !== undefined)
        headers.Host = opts.host;
    return headers;
}
function viewerUrl(origin, taskId) {
    const base = origin.replace("http:", "ws:") + COMPUTER_STREAM_PATH;
    return taskId !== undefined ? `${base}?taskId=${encodeURIComponent(taskId)}` : base;
}
function expectRefused(origin, opts) {
    const ws = new WebSocket(viewerUrl(origin, opts.taskId), { headers: viewerHeaders(origin, opts) });
    cleanups.push(() => ws.terminate());
    return new Promise((resolve, reject) => {
        ws.on("unexpected-response", (_req, res) => resolve(res.statusCode ?? 0));
        ws.on("open", () => reject(new Error("upgrade should have been refused")));
        ws.on("error", () => undefined);
    });
}
async function connectViewer(origin, opts) {
    const ws = new WebSocket(viewerUrl(origin, opts.taskId), {
        headers: viewerHeaders(origin, opts),
        ...(opts.autoPong === false ? { autoPong: false } : {}),
    });
    cleanups.push(() => ws.terminate());
    const msgs = [];
    const bins = [];
    const closed = new Promise((resolve) => {
        ws.on("close", (code, reason) => resolve({ code, reason: reason.toString() }));
    });
    ws.on("message", (raw, isBinary) => {
        if (isBinary)
            bins.push(new Uint8Array(raw));
        else
            msgs.push(JSON.parse(raw.toString()));
    });
    await new Promise((resolve, reject) => {
        ws.on("open", () => resolve());
        ws.on("error", reject);
        ws.on("unexpected-response", (_req, res) => reject(new Error("refused " + res.statusCode)));
    });
    return {
        ws,
        msgs,
        bins,
        closed,
        send: (msg) => ws.send(JSON.stringify(msg)),
        sendRaw: (data) => ws.send(data),
        close: () => ws.close(),
    };
}
function seedTask(app, opts = {}) {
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
    const botId = app.store.createBot(opts.botName ?? "预览助手");
    const convId = app.store.createConversation(botId, "预览会话");
    const taskId = app.store.accept(convId, "操作电脑", id(), app.store.session);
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
        worker_instance_id: "worker-preview",
        model_connection_id: connId,
        model_connection_version: 1,
        model_id: "test-model",
        status: "active",
        started_at: now(),
    });
    const status = opts.status ?? "running";
    const endedAt = opts.endedAt ?? (["succeeded", "failed", "cancelled"].includes(status) ? now() : null);
    app.store.run("UPDATE tasks SET status=?, ended_at=? WHERE id=?", status, endedAt, taskId);
    return { botId, convId, taskId, runtimeId, runId };
}
function addComputerCall(app, ctx, opts) {
    const callId = id();
    const toolName = opts.toolName ?? "device.computer";
    const args = {
        action: toolName,
        deviceId: opts.deviceId,
        operation: opts.operation ?? "get_window_state",
        ...(opts.parameters ? { parameters: opts.parameters } : {}),
    };
    const envelope = canonical({
        version: 1,
        callId,
        botId: ctx.botId,
        taskId: ctx.taskId,
        capability: toolName,
        targetId: opts.deviceId,
        arguments: args,
    });
    const status = opts.status ?? "executing";
    const resultJson = status === "succeeded" || status === "failed" ? JSON.stringify({ ok: status === "succeeded" }) : null;
    const createdAt = opts.createdAt ?? now();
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
        arguments_json: canonical(args),
        canonical_envelope: envelope,
        argument_hash: hash(envelope),
        status,
        authorization_snapshot_json: JSON.stringify({ policyVersion: 1, localPolicyVersion: 1 }),
        result_json: resultJson,
        result_hash: resultJson ? hash(resultJson) : null,
        created_at: createdAt,
    });
    const shouldDeliver = opts.delivered ?? ["executing", "succeeded", "failed", "unknown", "cancelled"].includes(status);
    if (shouldDeliver) {
        const localGrant = app.store.get("SELECT policy_version, scope_json FROM device_local_grants WHERE device_id=? AND local_grant_id='shared'", opts.deviceId);
        if (localGrant) {
            const issued = Math.max(createdAt + 1, now());
            const deadline = issued + 120_000;
            const grantId = id();
            const hasInflight = Boolean(app.store.get("SELECT 1 FROM device_calls WHERE device_id=? AND status IN ('delivered','running','unknown')", opts.deviceId));
            const dcStatus = status === "executing" && !hasInflight
                ? "delivered"
                : status === "failed"
                    ? "failed"
                    : status === "cancelled"
                        ? "cancelled"
                        : "succeeded";
            const dcResultJson = dcStatus === "succeeded" || dcStatus === "failed" ? (resultJson ?? JSON.stringify({ ok: dcStatus === "succeeded" })) : null;
            app.store.insert("device_grants", {
                id: grantId,
                ...app.store.scope(),
                bot_id: ctx.botId,
                device_id: opts.deviceId,
                local_grant_id: "shared",
                local_policy_version: Number(localGrant.policy_version),
                scope_json: String(localGrant.scope_json),
                status: "active",
                created_at: issued,
                expires_at: deadline,
            });
            app.store.insert("device_calls", {
                id: callId,
                ...app.store.scope(),
                bot_id: ctx.botId,
                device_id: opts.deviceId,
                grant_id: grantId,
                local_grant_id: "shared",
                grant_version: 1,
                local_policy_version: Number(localGrant.policy_version),
                status: dcStatus,
                delivery_count: 1,
                lease_seq: 1,
                lease_issued_at: issued,
                lease_expires_at: issued + 30_000,
                deadline_at: deadline,
                result_json: dcResultJson,
                result_hash: dcResultJson ? hash(dcResultJson) : null,
                received_at: dcResultJson ? issued + 1 : null,
                created_at: issued - 1,
            });
        }
    }
    return { callId, args, row: app.store.get("SELECT * FROM tool_calls WHERE id=?", callId) };
}
describe("computer preview viewer stream", () => {
    it("enforces owner authentication, host/origin checks, stock_ rejection, and per-session limit of 4", async () => {
        const f = await createFixture();
        const client = await f.login("iPhone");
        const ctx = seedTask(f.app);
        // Missing token / bad token / bad origin / bad host
        expect(await expectRefused(f.origin, { taskId: ctx.taskId, origin: f.origin })).toBe(401);
        expect(await expectRefused(f.origin, { taskId: ctx.taskId, bearer: "wrong-token" })).toBe(401);
        expect(await expectRefused(f.origin, { taskId: ctx.taskId, cookie: client.token, origin: "https://evil.example" })).toBe(403);
        expect(await expectRefused(f.origin, { taskId: ctx.taskId, bearer: client.token, host: "evil.example:80" })).toBe(403);
        expect(await expectRefused(f.origin, { taskId: ctx.taskId, cookie: client.token, origin: null })).toBe(403);
        // Native Bearer (no Origin) and browser Cookie (same Origin) both succeed, up to 4 per session
        const v1 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
        const v2 = await connectViewer(f.origin, { taskId: ctx.taskId, cookie: client.token, origin: f.origin });
        const v3 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
        const v4 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
        await until(() => f.app.computerPreview.size === 4, "4 sockets open");
        // 5th socket for the same session is refused with 429
        expect(await expectRefused(f.origin, { taskId: ctx.taskId, bearer: client.token })).toBe(429);
        // Another owner session still has its own quota
        const otherSession = await f.login("iPad");
        const vOther = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: otherSession.token });
        expect(vOther.ws.readyState).toBe(WebSocket.OPEN);
        // Closing one frees a slot for the first session
        v1.close();
        await v1.closed;
        const v5 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
        expect(v5.ws.readyState).toBe(WebSocket.OPEN);
        v2.close();
        v3.close();
        v4.close();
        v5.close();
        vOther.close();
    });
    it("rejects stock_ delegated finance sessions at COMPUTER_STREAM_PATH", async () => {
        const provider = await startFakeIdentity();
        cleanups.push(() => provider.close());
        const serviceKey = randomBytes(32).toString("hex");
        const scope = { issuer: provider.origin, subject: "synthetic-other-uid", coreId: "fixture-core", instanceId: "fixture-stock", delegationId: "fixture-binding" };
        const financeServer = createServer((request, response) => {
            void (async () => {
                const url = new URL(request.url, "http://localhost");
                let raw = "";
                for await (const chunk of request)
                    raw += chunk;
                const data = raw ? JSON.parse(raw) : {};
                const route = url.pathname.replace("/api/v1/finance/", "");
                const grant = { ...scope, delegationToken: "lease-1", refreshToken: "refresh-1", expiresAt: Date.now() + 900_000 };
                response.writeHead(200, { "Content-Type": "application/json" });
                if (route === "session-exchanges/redeem" && data.code === "verified")
                    response.end(JSON.stringify(grant));
                else if (route === "delegations/verify")
                    response.end(JSON.stringify(grant));
                else if (route === "tools")
                    response.end(JSON.stringify({ tools: [{ name: "call_api", description: "fixture", inputSchema: { type: "object" } }] }));
                else if (route === "history")
                    response.end(JSON.stringify({ messages: [], nextCursor: 0, hasMore: false }));
                else
                    response.end(JSON.stringify({ events: [], nextCursor: 0 }));
            })();
        });
        await new Promise((resolve) => financeServer.listen(0, "127.0.0.1", resolve));
        cleanups.push(() => new Promise((resolve) => { financeServer.close(() => resolve()); financeServer.closeAllConnections(); }));
        const remote = `http://127.0.0.1:${financeServer.address().port}`;
        const dir = tempDir("nex-preview-stock-");
        const service = await createWorkspaceService({
            dir,
            key: randomBytes(32),
            token: "synthetic-bootstrap",
            identity: { fixtureOrigin: provider.origin },
            memoryRuntime: false,
            stock: { url: remote, token: serviceKey, coreId: scope.coreId, instanceId: scope.instanceId },
        });
        cleanups.push(() => service.close());
        const res = await fetch(service.origin + "/api/finance/exchange", {
            method: "POST",
            headers: { Authorization: "Bearer " + serviceKey, "Content-Type": "application/json" },
            body: JSON.stringify({ instanceId: scope.instanceId, code: "verified" }),
        });
        expect(res.status).toBe(200);
        const exchanged = await res.json();
        expect(exchanged.token.startsWith("stock_")).toBe(true);
        expect(await expectRefused(service.origin, { taskId: "any-task", bearer: exchanged.token })).toBe(403);
    });
    it("handles not_found, device_offline, and unsupported devices properly", async () => {
        const f = await createFixture();
        // 1. Non-existent task -> state ended not_found & close 1000
        const vMissing = await connectViewer(f.origin, { taskId: "no-such-task", bearer: OWNER });
        const missingClose = await vMissing.closed;
        expect(missingClose.code).toBe(1000);
        expect(vMissing.msgs).toEqual([{ type: "state", taskId: "no-such-task", status: "ended", reason: "not_found" }]);
        // 2. Empty taskId -> not_found
        const vEmpty = await connectViewer(f.origin, { bearer: OWNER });
        expect((await vEmpty.closed).code).toBe(1000);
        expect(vEmpty.msgs[0]).toMatchObject({ type: "state", status: "ended", reason: "not_found" });
        // 3. Offline device -> state ended device_offline & close 1000
        const pairOffline = (await f.api("devices", { name: "OfflineMac", platform: "macos" })).data;
        const ctxOffline = seedTask(f.app);
        addComputerCall(f.app, ctxOffline, { deviceId: pairOffline.deviceId });
        const vOffline = await connectViewer(f.origin, { taskId: ctxOffline.taskId, bearer: OWNER });
        const offlineClose = await vOffline.closed;
        expect(offlineClose.code).toBe(1000);
        expect(vOffline.msgs).toEqual([
            { type: "state", taskId: ctxOffline.taskId, status: "ended", reason: "device_offline", deviceId: pairOffline.deviceId, deviceName: "OfflineMac", devicePlatform: "macos" },
        ]);
        // 4. Online device without computerPreview -> state unsupported, stays open until task ends, never sends active:true
        const legacyDev = await connectDevice(f.origin, f.api, { name: "CuaWin", platform: "windows", computer: true, computerPreview: false });
        const ctxUnsup = seedTask(f.app);
        const callUnsup = addComputerCall(f.app, ctxUnsup, { deviceId: legacyDev.id, operation: "launch_app", parameters: { name: "Calculator" } });
        const vUnsup = await connectViewer(f.origin, { taskId: ctxUnsup.taskId, bearer: OWNER });
        await until(() => vUnsup.msgs.length >= 2, "unsupported state and replayed step");
        expect(vUnsup.msgs[0]).toEqual({
            type: "state",
            taskId: ctxUnsup.taskId,
            status: "unsupported",
            deviceId: legacyDev.id,
            deviceName: "CuaWin",
            devicePlatform: "windows",
        });
        expect(vUnsup.msgs[1]).toMatchObject({
            type: "step",
            callId: callUnsup.callId,
            text: summarizeComputerCall(callUnsup.args),
            status: "running",
        });
        expect(legacyDev.previewControls()).toHaveLength(0);
        expect(vUnsup.ws.readyState).toBe(WebSocket.OPEN);
        // Finishes when task settles
        f.app.runtime.finishTask(ctxUnsup.taskId, "succeeded", "done");
        expect((await vUnsup.closed).code).toBe(1000);
        expect(vUnsup.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxUnsup.taskId, status: "ended", reason: "finished" });
    });
    it("manages single stream start, keepalive renewal, and stop across multiple viewers and eligibility states", async () => {
        const f = await createFixture({ keepaliveMs: 60, recheckMs: 50 });
        const dev = await connectDevice(f.origin, f.api, { name: "LiveMac", computer: true, computerPreview: true });
        const ctx = seedTask(f.app, { status: "running" });
        addComputerCall(f.app, ctx, { deviceId: dev.id });
        // Viewer 1 starts stream
        const v1 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        const firstStart = await until(() => dev.previewControls().find((c) => c.active === true), "initial active:true");
        const streamId = firstStart.streamId;
        expect(streamId.length).toBeGreaterThan(8);
        // Viewer 2 joins the same task: reuses the SAME stream without opening a second streamId
        const v2 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => v2.msgs.some((m) => m.type === "state" && m.status === "waiting"), "v2 waiting");
        expect(f.app.computerPreview.activeStreams).toBe(1);
        // Keepalive re-sends active:true with the same streamId
        await until(() => dev.previewControls().filter((c) => c.active === true && c.streamId === streamId).length >= 2, "keepalive renewal");
        // Closing viewer 1 leaves stream running for viewer 2
        v1.close();
        await v1.closed;
        await wait(80);
        expect(dev.previewControls().some((c) => c.active === false)).toBe(false);
        expect(f.app.computerPreview.activeStreams).toBe(1);
        // Closing last viewer stops stream with active:false
        v2.close();
        await v2.closed;
        await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === streamId), "stop active:false");
        expect(f.app.computerPreview.activeStreams).toBe(0);
        // awaiting_approval is eligible to stream; paused is NOT
        f.app.store.run("UPDATE tasks SET status='awaiting_approval' WHERE id=?", ctx.taskId);
        const v3 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        const approvalStart = await until(() => dev.previewControls().find((c) => c.active === true && c.streamId !== streamId), "awaiting_approval start");
        f.app.store.run("UPDATE tasks SET status='paused' WHERE id=?", ctx.taskId);
        await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === approvalStart.streamId), "stop on paused");
        v3.close();
        await v3.closed;
    });
    it("filters frames by callId, encodes binary frames, forwards ticks and paused states, and enforces latest-frame-wins backpressure", async () => {
        const f = await createFixture();
        const dev = await connectDevice(f.origin, f.api, { name: "StreamMac", computer: true, computerPreview: true });
        const ctx1 = seedTask(f.app);
        const ctx2 = seedTask(f.app);
        const call1 = addComputerCall(f.app, ctx1, { deviceId: dev.id });
        const call2 = addComputerCall(f.app, ctx2, { deviceId: dev.id });
        const vFast = await connectViewer(f.origin, { taskId: ctx1.taskId, bearer: OWNER });
        const vSlow = await connectViewer(f.origin, { taskId: ctx1.taskId, bearer: OWNER });
        const start = await until(() => dev.previewControls().find((c) => c.active === true), "stream start");
        const streamId = start.streamId;
        // 1. Frame with foreign task's callId or unknown callId MUST be filtered out
        const foreignBytes = makeJpeg(320, 240, 1);
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 1,
            callId: call2.callId,
            capturedAt: 1000,
            window: { pid: 1, windowId: 1, app: "SecretApp", title: "Private" },
            width: 320,
            height: 240,
            jpeg: foreignBytes.toString("base64"),
        });
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 2,
            callId: "unknown-call-id",
            capturedAt: 1001,
            window: { pid: 1, windowId: 1, app: "Ghost", title: "None" },
            width: 320,
            height: 240,
            jpeg: foreignBytes.toString("base64"),
        });
        await wait(60);
        expect(vFast.bins).toHaveLength(0);
        expect(vFast.msgs.some((m) => m.type === "state" && m.status === "live")).toBe(false);
        // 2. Valid frame for ctx1 -> state live + binary frame decoded by decodeViewerFrame
        const jpeg1 = makeJpeg(960, 600, 10);
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 10,
            callId: call1.callId,
            capturedAt: 1700000001000,
            window: { pid: 77, windowId: 88, app: "Safari", title: "NexBot" },
            width: 960,
            height: 600,
            jpeg: jpeg1.toString("base64"),
        });
        await until(() => vFast.bins.length === 1 && vSlow.bins.length === 1, "first live frame");
        expect(vFast.msgs.find((m) => m.type === "state" && m.status === "live")).toEqual({
            type: "state",
            taskId: ctx1.taskId,
            status: "live",
            deviceId: dev.id,
            deviceName: "StreamMac",
            devicePlatform: "macos",
            app: "Safari",
            title: "NexBot",
        });
        const decoded1 = decodeViewerFrame(vFast.bins[0]);
        expect(decoded1).not.toBeNull();
        expect(decoded1.seq).toBe(10);
        expect(decoded1.width).toBe(960);
        expect(decoded1.height).toBe(600);
        expect(decoded1.capturedAt).toBe(1700000001000);
        expect(Buffer.from(decoded1.jpeg).equals(jpeg1)).toBe(true);
        // 3. Tick (frame without jpeg) -> { type: "tick", capturedAt }
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 11,
            callId: call1.callId,
            capturedAt: 1700000003000,
            window: { pid: 77, windowId: 88, app: "Safari", title: "NexBot" },
            width: 960,
            height: 600,
        });
        await until(() => vFast.msgs.some((m) => m.type === "tick" && m.capturedAt === 1700000003000), "tick");
        // 4. Backpressure on vSlow only: drop frames while bufferedAmount > PREVIEW_MAX_BUFFERED_BYTES, never queue
        const serverSockets = Array.from(f.app.computerPreview.wss.clients);
        expect(serverSockets).toHaveLength(2);
        // Identify which server socket belongs to vSlow by sending a unique ping/pong or inspecting order (vSlow connected 2nd)
        const slowServerWs = serverSockets[1];
        let fakeBuffered = PREVIEW_MAX_BUFFERED_BYTES + 1;
        Object.defineProperty(slowServerWs, "bufferedAmount", {
            configurable: true,
            get: () => fakeBuffered,
        });
        for (const seq of [12, 13, 14]) {
            dev.send({
                type: "computer.frame",
                streamId,
                seq,
                callId: call1.callId,
                capturedAt: 1700000000000 + seq * 1000,
                window: { pid: 77, windowId: 88, app: "Safari", title: "NexBot" },
                width: 960,
                height: 600,
                jpeg: makeJpeg(960, 600, seq).toString("base64"),
            });
        }
        await until(() => vFast.bins.length === 4, "fast viewer got seq 12,13,14");
        expect(vSlow.bins.length).toBe(1); // still only seq 10
        expect(f.app.computerPreview.droppedBackpressureFrames).toBeGreaterThanOrEqual(3);
        // Drain vSlow and send seq 15: vSlow gets ONLY seq 15 (12, 13, 14 were never queued)
        fakeBuffered = 0;
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 15,
            callId: call1.callId,
            capturedAt: 1700000015000,
            window: { pid: 77, windowId: 88, app: "Safari", title: "NexBot" },
            width: 960,
            height: 600,
            jpeg: makeJpeg(960, 600, 15).toString("base64"),
        });
        await until(() => vSlow.bins.length === 2, "slow viewer gets latest seq 15");
        expect(decodeViewerFrame(vSlow.bins[1])?.seq).toBe(15);
        // 5. Paused state (and foreign callId paused ignored)
        dev.send({ type: "computer.preview.paused", streamId, callId: call2.callId, reason: "window_gone" });
        await wait(40);
        expect(vFast.msgs.some((m) => m.type === "state" && m.status === "paused")).toBe(false);
        dev.send({ type: "computer.preview.paused", streamId, callId: call1.callId, reason: "screen_locked" });
        await until(() => vFast.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "screen_locked"), "paused");
        // Late joiner immediately receives current paused state
        const vLate = await connectViewer(f.origin, { taskId: ctx1.taskId, bearer: OWNER });
        await until(() => vLate.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "screen_locked"), "late paused");
        vFast.close();
        vSlow.close();
        vLate.close();
    });
    it("replays latest PREVIEW_STEP_HISTORY steps on connect and pushes live steps including transition from waiting", async () => {
        const f = await createFixture();
        const dev = await connectDevice(f.origin, f.api, { name: "StepHost", computer: true, computerPreview: true });
        // Part A: replay last 5 of 7 historical steps in chronological order
        const ctxHist = seedTask(f.app);
        const createdCalls = [];
        for (let i = 1; i <= 7; i++) {
            createdCalls.push(addComputerCall(f.app, ctxHist, {
                deviceId: dev.id,
                operation: "click",
                parameters: { x: i * 10, y: i * 20 },
                status: i === 7 ? "executing" : "succeeded",
                createdAt: 10_000 + i * 100,
                delivered: false,
            }));
        }
        const vHist = await connectViewer(f.origin, { taskId: ctxHist.taskId, bearer: OWNER });
        await until(() => vHist.msgs.filter((m) => m.type === "step").length === PREVIEW_STEP_HISTORY, "5 replayed steps");
        const replayed = vHist.msgs.filter((m) => m.type === "step");
        expect(replayed.map((s) => s.callId)).toEqual(createdCalls.slice(2).map((c) => c.callId));
        expect(replayed[0]).toMatchObject({ text: summarizeComputerCall(createdCalls[2].args), status: "done" });
        expect(replayed[4]).toMatchObject({ text: summarizeComputerCall(createdCalls[6].args), status: "running" });
        vHist.close();
        await vHist.closed;
        // Part B: viewer connects BEFORE any device.computer call -> starts waiting -> live step arrives & opens stream
        const ctxLive = seedTask(f.app);
        const vLive = await connectViewer(f.origin, { taskId: ctxLive.taskId, bearer: OWNER });
        await until(() => vLive.msgs.some((m) => m.type === "state" && m.status === "waiting"), "initial waiting");
        expect(dev.previewControls().filter((c) => c.active)).toHaveLength(1); // only from ctxHist earlier
        const liveCall = addComputerCall(f.app, ctxLive, {
            deviceId: dev.id,
            operation: "hotkey",
            parameters: { keys: ["cmd", "l"] },
            status: "executing",
            delivered: false,
        });
        const execPromise = f.app.gateway.execute(liveCall.row, liveCall.args);
        const wire = await until(() => dev.msgs.find((m) => m.type === "call" && m.callId === liveCall.callId), "call sent");
        await until(() => vLive.msgs.some((m) => m.type === "step" && m.callId === liveCall.callId && m.status === "running"), "live running step");
        await until(() => f.app.computerPreview.activeStreams === 1, "stream started on first computer step");
        const okResult = { text: "pid-events unverifiable", structured: { via: "pid-events", pointer: { x: 0.25, y: 0.5 } }, isError: false };
        dev.send({
            type: "result",
            callId: liveCall.callId,
            argumentHash: wire.argumentHash,
            resultHash: hash(JSON.stringify(okResult)),
            result: okResult,
            failed: false,
        });
        await execPromise;
        await until(() => vLive.msgs.some((m) => m.type === "step" && m.callId === liveCall.callId && m.status === "done" && m.text === summarizeComputerCall(liveCall.args)), "live done step");
        const liveSteps = vLive.msgs.filter((m) => m.type === "step" && m.callId === liveCall.callId);
        expect(liveSteps.find((m) => m.status === "running")?.pointer).toBeUndefined();
        expect(liveSteps.find((m) => m.status === "done")?.pointer).toEqual({ x: 0.25, y: 0.5 });
        // A replay rebuilds steps from tool_calls and never carries a pointer.
        const vAgain = await connectViewer(f.origin, { taskId: ctxLive.taskId, bearer: OWNER });
        await until(() => vAgain.msgs.some((m) => m.type === "step" && m.callId === liveCall.callId), "replayed live step");
        expect(vAgain.msgs.some((m) => m.type === "step" && "pointer" in m)).toBe(false);
        vAgain.close();
        await vAgain.closed;
        vLive.close();
        await vLive.closed;
    });
    it("immediately ends stream and sends active:false on cancel, settlement, session revocation, and device disconnect", async () => {
        const f = await createFixture();
        const dev = await connectDevice(f.origin, f.api, { name: "CancelMac", computer: true, computerPreview: true });
        // 1. Task cancel via POST /api/cancel
        const ctxCancel = seedTask(f.app);
        addComputerCall(f.app, ctxCancel, { deviceId: dev.id });
        const vCancel = await connectViewer(f.origin, { taskId: ctxCancel.taskId, bearer: OWNER });
        const start1 = await until(() => dev.previewControls().find((c) => c.active === true), "start 1");
        expect((await f.api("cancel", { taskId: ctxCancel.taskId })).status).toBe(200);
        const cancelClosed = await vCancel.closed;
        expect(cancelClosed.code).toBe(1000);
        expect(vCancel.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxCancel.taskId, status: "ended", reason: "cancelled" });
        await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === start1.streamId), "active:false on cancel");
        // 2. Task failure
        const ctxFail = seedTask(f.app);
        addComputerCall(f.app, ctxFail, { deviceId: dev.id });
        const vFail = await connectViewer(f.origin, { taskId: ctxFail.taskId, bearer: OWNER });
        const start2 = await until(() => dev.previewControls().find((c) => c.active === true && c.streamId !== start1.streamId), "start 2");
        f.app.runtime.finishTask(ctxFail.taskId, "failed", "boom");
        expect((await vFail.closed).code).toBe(1000);
        expect(vFail.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxFail.taskId, status: "ended", reason: "failed" });
        await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === start2.streamId), "active:false on fail");
        // 3. Session revocation
        const client = await f.login("RevokedPhone");
        const ctxRevoke = seedTask(f.app);
        addComputerCall(f.app, ctxRevoke, { deviceId: dev.id });
        const vRevoke = await connectViewer(f.origin, { taskId: ctxRevoke.taskId, bearer: client.token });
        const start3 = await until(() => dev.previewControls().find((c) => c.active === true && ![start1.streamId, start2.streamId].includes(c.streamId)), "start 3");
        expect((await f.api("clients/revoke", { sessionId: client.sessionId })).status).toBe(200);
        const revokeClosed = await vRevoke.closed;
        expect(revokeClosed.code).toBe(4401);
        expect(vRevoke.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxRevoke.taskId, status: "ended", reason: "session_lost" });
        await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === start3.streamId), "active:false on revoke");
        // 4. Device disconnect -> device_offline
        const ctxDrop = seedTask(f.app);
        addComputerCall(f.app, ctxDrop, { deviceId: dev.id });
        const vDrop = await connectViewer(f.origin, { taskId: ctxDrop.taskId, bearer: OWNER });
        await until(() => f.app.computerPreview.activeStreams === 1, "stream active before drop");
        dev.close();
        expect((await vDrop.closed).code).toBe(1000);
        expect(vDrop.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctxDrop.taskId, status: "ended", reason: "device_offline" });
        expect(f.app.computerPreview.activeStreams).toBe(0);
    });
    it("answers ping with pong, closes with 1008 on any other viewer message or binary frame, and enforces WS ping/pong liveness", async () => {
        const f = await createFixture({ pingMs: 40, pongTimeoutMs: 110 });
        const dev = await connectDevice(f.origin, f.api, { name: "RoMac", computer: true, computerPreview: true });
        const ctx = seedTask(f.app);
        addComputerCall(f.app, ctx, { deviceId: dev.id });
        // Valid ping -> pong
        const vPing = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        vPing.send({ type: "ping" });
        await until(() => vPing.msgs.some((m) => m.type === "pong"), "pong");
        // Illegal JSON command -> 1008, nothing sent to device
        const beforeDeviceMsgs = dev.msgs.length;
        vPing.send({ type: "click", x: 1, y: 2 });
        expect((await vPing.closed).code).toBe(1008);
        // Extra key on ping -> 1008
        const vExtra = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        vExtra.send({ type: "ping", extra: true });
        expect((await vExtra.closed).code).toBe(1008);
        // Malformed text -> 1008
        const vBadJson = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        vBadJson.sendRaw("not-json");
        expect((await vBadJson.closed).code).toBe(1008);
        // Binary frame from viewer -> 1008
        const vBin = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        vBin.sendRaw(Buffer.from([1, 2, 3, 4]));
        expect((await vBin.closed).code).toBe(1008);
        // Device only ever saw computer.preview controls, never viewer input
        expect(dev.msgs.slice(beforeDeviceMsgs).every((m) => m.type === "computer.preview")).toBe(true);
        // Unresponsive viewer is terminated after pongTimeoutMs
        const vSilent = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER, autoPong: false });
        const silentClosed = await vSilent.closed;
        expect(silentClosed.code).toBe(1006);
    });
    it("routes /api/computer/stream by session token across workspaces and isolates tasks", async () => {
        const root = tempDir("nex-preview-ws-");
        const provider = await startFakeIdentity();
        cleanups.push(() => provider.close());
        const options = {
            dir: root,
            key: randomBytes(32),
            token: "synthetic-bootstrap",
            identity: { fixtureOrigin: provider.origin },
            memoryRuntime: false,
        };
        const legacy = await createPersonalApp(options);
        const operator = legacy.store.get("SELECT * FROM user_sessions WHERE id=?", legacy.store.session);
        const ownerChallenge = legacy.identity.start({ account: "owner@example.test", name: "Owner" }, operator);
        const ownerLogin = await legacy.identity.respond({ ...ownerChallenge, password: " synthetic password " }, operator);
        await legacy.close();
        const service = await createWorkspaceService(options);
        cleanups.push(() => service.close());
        const api = async (route, token, data) => {
            const res = await fetch(service.origin + "/api/" + route, {
                headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
                ...(data ? { method: "POST", body: JSON.stringify(data) } : {}),
            });
            return { status: res.status, data: await res.json() };
        };
        const startOther = await api("auth/start", "", { account: "other@example.test", name: "OtherClient" });
        const otherLogin = (await api("auth/respond", "", { ...startOther.data, password: " synthetic password " })).data;
        const tenant = Array.from(service.workspaces.values())[0];
        const devOther = await connectDevice(service.origin, (r, d, t) => api(r, t ?? otherLogin.token, d), {
            name: "OtherMac",
            token: otherLogin.token,
            computer: true,
            computerPreview: true,
        });
        const ctxOther = seedTask(tenant);
        const callOther = addComputerCall(tenant, ctxOther, { deviceId: devOther.id });
        // Primary owner cannot watch tenant's task -> not_found
        const vCross = await connectViewer(service.origin, { taskId: ctxOther.taskId, bearer: ownerLogin.token });
        expect((await vCross.closed).code).toBe(1000);
        expect(vCross.msgs).toEqual([{ type: "state", taskId: ctxOther.taskId, status: "ended", reason: "not_found" }]);
        // Tenant owner routes to tenant workspace and receives live frames
        const vOwn = await connectViewer(service.origin, { taskId: ctxOther.taskId, bearer: otherLogin.token });
        const ctrl = await until(() => devOther.previewControls().find((c) => c.active === true), "tenant stream start");
        const img = makeJpeg(640, 480, 99);
        devOther.send({
            type: "computer.frame",
            streamId: ctrl.streamId,
            seq: 1,
            callId: callOther.callId,
            capturedAt: 1700000099000,
            window: { pid: 5, windowId: 6, app: "Notes", title: "Tenant" },
            width: 640,
            height: 480,
            jpeg: img.toString("base64"),
        });
        await until(() => vOwn.bins.length === 1, "tenant live frame");
        expect(decodeViewerFrame(vOwn.bins[0])?.seq).toBe(1);
        vOwn.close();
        await vOwn.closed;
    });
    it("periodic recheck ends viewers when session expires in DB without explicit hook", async () => {
        const f = await createFixture({ recheckMs: 50, reauthMs: 50 });
        const dev = await connectDevice(f.origin, f.api, { name: "RecheckMac", computer: true, computerPreview: true });
        const client = await f.login("ExpiringPhone");
        const ctx = seedTask(f.app);
        addComputerCall(f.app, ctx, { deviceId: dev.id });
        const viewer = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
        const ctrl = await until(() => dev.previewControls().find((c) => c.active === true), "stream start");
        // Revoke session directly in DB (bypassing HTTP endpoint hooks) to verify periodic recheck catches it.
        f.app.store.run("UPDATE user_sessions SET revoked_at=? WHERE id=?", now(), client.sessionId);
        const closed = await viewer.closed;
        expect(closed.code).toBe(4401);
        expect(viewer.msgs.at(-1)).toMatchObject({ type: "state", taskId: ctx.taskId, status: "ended", reason: "session_lost" });
        await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === ctrl.streamId), "stop on recheck");
    });
    it("shares one per-device stream across two watched tasks on the same device and keeps streaming until all viewers leave", async () => {
        const f = await createFixture({ keepaliveMs: 60, recheckMs: 50 });
        const dev = await connectDevice(f.origin, f.api, { name: "SharedMac", computer: true, computerPreview: true });
        const taskA = seedTask(f.app, { status: "awaiting_approval", botName: "助手A" });
        const taskB = seedTask(f.app, { status: "running", botName: "助手B" });
        const callA = addComputerCall(f.app, taskA, { deviceId: dev.id });
        const callB = addComputerCall(f.app, taskB, { deviceId: dev.id });
        const vA = await connectViewer(f.origin, { taskId: taskA.taskId, bearer: OWNER });
        const start = await until(() => dev.previewControls().find((c) => c.active === true), "single stream start");
        const streamId = start.streamId;
        await until(() => vA.msgs.some((m) => m.type === "state" && m.status === "waiting"), "vA waiting");
        // Second viewer opens task B on the SAME device: reuses the single device streamId.
        const vB = await connectViewer(f.origin, { taskId: taskB.taskId, bearer: OWNER });
        await until(() => vB.msgs.some((m) => m.type === "state" && m.status === "waiting"), "vB waiting");
        await until(() => dev.previewControls().filter((c) => c.active === true).length >= 2, "keepalive renewal");
        const allStreamIds = new Set(dev.previewControls().map((c) => c.streamId));
        expect(Array.from(allStreamIds)).toEqual([streamId]);
        expect(f.app.computerPreview.activeStreams).toBe(1);
        expect(dev.previewControls().some((c) => c.active === false)).toBe(false);
        // Frame belonging to task B routes only to vB, never to vA.
        const frameB = makeJpeg(800, 600, 2);
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 1,
            callId: callB.callId,
            capturedAt: 1700000010000,
            window: { pid: 10, windowId: 20, app: "Terminal", title: "TaskB" },
            width: 800,
            height: 600,
            jpeg: frameB.toString("base64"),
        });
        await until(() => vB.bins.length === 1, "vB got frame");
        await wait(40);
        expect(vA.bins).toHaveLength(0);
        expect(vA.msgs.some((m) => m.type === "state" && m.status === "live")).toBe(false);
        // Late joiner for task B immediately gets task B's cached frame; late joiner for task A stays waiting.
        const vB2 = await connectViewer(f.origin, { taskId: taskB.taskId, bearer: OWNER });
        await until(() => vB2.bins.length === 1, "vB2 cached frame");
        expect(decodeViewerFrame(vB2.bins[0])?.seq).toBe(1);
        vB2.close();
        await vB2.closed;
        // Unscoped paused (no callId) notifies still-waiting task A without disturbing live task B.
        dev.send({ type: "computer.preview.paused", streamId, reason: "no_window" });
        await until(() => vA.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "no_window"), "vA paused");
        await wait(30);
        expect(vB.msgs.some((m) => m.type === "state" && m.status === "paused")).toBe(false);
        // Scoped paused for task A does not disturb task B either.
        dev.send({ type: "computer.preview.paused", streamId, callId: callA.callId, reason: "window_hidden" });
        await until(() => vA.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "window_hidden"), "vA window_hidden");
        expect(vB.msgs.some((m) => m.type === "state" && m.status === "paused")).toBe(false);
        // Closing task A viewer (and cancelling task A) must NOT stop the shared device stream while task B is watched.
        vA.close();
        await vA.closed;
        f.app.computerPreview.onTaskCancelled(taskA.taskId);
        await wait(80);
        expect(dev.previewControls().some((c) => c.active === false)).toBe(false);
        expect(f.app.computerPreview.activeStreams).toBe(1);
        // Task B keeps receiving frames on the same streamId uninterrupted.
        const frameB2 = makeJpeg(800, 600, 4);
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 2,
            callId: callB.callId,
            capturedAt: 1700000020000,
            window: { pid: 10, windowId: 20, app: "Terminal", title: "TaskB-2" },
            width: 800,
            height: 600,
            jpeg: frameB2.toString("base64"),
        });
        await until(() => vB.bins.length === 2, "vB keeps receiving frames after task A closed");
        expect(decodeViewerFrame(vB.bins[1])?.seq).toBe(2);
        // Closing the final viewer on the device sends active:false once for the shared streamId.
        vB.close();
        await vB.closed;
        await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === streamId), "final active:false");
        expect(f.app.computerPreview.activeStreams).toBe(0);
    });
    it("catches up a backpressured viewer with the cached lastFrame once a subsequent tick arrives", async () => {
        const f = await createFixture();
        const dev = await connectDevice(f.origin, f.api, { name: "CatchupMac", computer: true, computerPreview: true });
        const ctx = seedTask(f.app);
        const call = addComputerCall(f.app, ctx, { deviceId: dev.id });
        const vFast = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        const vSlow = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        const start = await until(() => dev.previewControls().find((c) => c.active === true), "stream start");
        const streamId = start.streamId;
        await until(() => vFast.msgs.some((m) => m.type === "state") && vSlow.msgs.some((m) => m.type === "state"), "viewers ready");
        // Put both viewers into paused state first so recovery-after-backpressure is also verified.
        dev.send({ type: "computer.preview.paused", streamId, callId: call.callId, reason: "screen_locked" });
        await until(() => vFast.msgs.some((m) => m.type === "state" && m.status === "paused") &&
            vSlow.msgs.some((m) => m.type === "state" && m.status === "paused"), "both paused");
        const serverSockets = Array.from(f.app.computerPreview.wss.clients);
        expect(serverSockets).toHaveLength(2);
        const slowServerWs = serverSockets[1];
        let fakeBuffered = PREVIEW_MAX_BUFFERED_BYTES + 1;
        Object.defineProperty(slowServerWs, "bufferedAmount", {
            configurable: true,
            get: () => fakeBuffered,
        });
        // Screen unlocks and emits seq 12; vFast gets it, vSlow drops it due to backpressure.
        const jpeg12 = makeJpeg(960, 600, 12);
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 12,
            callId: call.callId,
            capturedAt: 1700000012000,
            window: { pid: 55, windowId: 66, app: "Safari", title: "Unlocked" },
            width: 960,
            height: 600,
            jpeg: jpeg12.toString("base64"),
        });
        await until(() => vFast.bins.length === 1, "vFast got seq 12");
        await wait(30);
        expect(vSlow.bins).toHaveLength(0);
        expect(vSlow.msgs.some((m) => m.type === "state" && m.status === "live")).toBe(false);
        // Picture becomes idle; backpressure clears on vSlow; device sends an unchanged tick for the same callId.
        fakeBuffered = 0;
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 13,
            callId: call.callId,
            capturedAt: 1700000014000,
            window: { pid: 55, windowId: 66, app: "Safari", title: "Unlocked" },
            width: 960,
            height: 600,
        });
        await until(() => vSlow.bins.length === 1, "vSlow caught up with seq 12 on tick");
        expect(decodeViewerFrame(vSlow.bins[0])?.seq).toBe(12);
        expect(Buffer.from(decodeViewerFrame(vSlow.bins[0]).jpeg).equals(jpeg12)).toBe(true);
        expect(vSlow.msgs.some((m) => m.type === "state" && m.status === "live" && m.title === "Unlocked")).toBe(true);
        await until(() => vSlow.msgs.some((m) => m.type === "tick" && m.capturedAt === 1700000014000), "vSlow tick");
        await until(() => vFast.msgs.some((m) => m.type === "tick" && m.capturedAt === 1700000014000), "vFast tick");
        // vFast already received seq 12 and must not receive a duplicate binary frame.
        expect(vFast.bins).toHaveLength(1);
        // Another tick does not re-send seq 12 to vSlow either.
        dev.send({
            type: "computer.frame",
            streamId,
            seq: 14,
            callId: call.callId,
            capturedAt: 1700000016000,
            window: { pid: 55, windowId: 66, app: "Safari", title: "Unlocked" },
            width: 960,
            height: 600,
        });
        await until(() => vSlow.msgs.some((m) => m.type === "tick" && m.capturedAt === 1700000016000), "vSlow second tick");
        expect(vSlow.bins).toHaveLength(1);
        vFast.close();
        vSlow.close();
    });
    it("ignores rejected device.computer calls when resolving latestComputerDeviceId", async () => {
        const f = await createFixture();
        const pairOffline = (await f.api("devices", { name: "RejectedMac", platform: "macos" })).data;
        const ctx = seedTask(f.app);
        addComputerCall(f.app, ctx, { deviceId: pairOffline.deviceId, status: "rejected" });
        // Rejected call must not bind viewer to RejectedMac (would end with device_offline otherwise).
        const viewer = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => viewer.msgs.some((m) => m.type === "state" && m.status === "waiting"), "viewer stays waiting");
        expect(viewer.msgs[0]).toEqual({ type: "state", taskId: ctx.taskId, status: "waiting" });
        expect(viewer.ws.readyState).toBe(WebSocket.OPEN);
        viewer.close();
        await viewer.closed;
    });
    it("drops undelivered awaiting_approval frames, unbinds on rejection, and cleanly rebinds using a cursor after recheck", async () => {
        const f = await createFixture({ keepaliveMs: 60, recheckMs: 50 });
        const dev = await connectDevice(f.origin, f.api, { name: "RejectStreamMac", computer: true, computerPreview: true });
        // Case 1: Undelivered awaiting_approval call must NOT produce live frames even if device sends one.
        const ctx = seedTask(f.app, { status: "awaiting_approval" });
        const pendingCall = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "awaiting_approval" });
        const viewer = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        const start = await until(() => dev.previewControls().find((c) => c.active === true), "stream starts on awaiting_approval");
        expect(start.allowedCallIds).toEqual([]);
        await until(() => viewer.msgs.some((m) => m.type === "state" && m.status === "waiting" && m.deviceId === dev.id), "viewer initially bound to device");
        dev.send({
            type: "computer.frame",
            streamId: start.streamId,
            seq: 1,
            callId: pendingCall.callId,
            capturedAt: 1700000010000,
            window: { pid: 10, windowId: 20, app: "Safari", title: "BeforeApproval" },
            width: 800,
            height: 600,
            jpeg: makeJpeg(800, 600, 1).toString("base64"),
        });
        await wait(50);
        expect(viewer.bins).toHaveLength(0);
        // Reject sole pending call -> unbinds viewer to device-less waiting and stops stream.
        f.app.store.run("UPDATE tool_calls SET status='rejected' WHERE id=?", pendingCall.callId);
        f.app.store.run("UPDATE tasks SET status='running' WHERE id=?", ctx.taskId);
        await until(() => dev.previewControls().some((c) => c.active === false && c.streamId === start.streamId), "device stream stops after sole computer call is rejected");
        expect(f.app.computerPreview.activeStreams).toBe(0);
        await until(() => viewer.msgs.some((m) => m.type === "state" && m.status === "waiting" && m.deviceId === undefined), "viewer transitions to unbound waiting");
        const unboundStates = viewer.msgs.filter((m) => m.type === "state" && m.status === "waiting" && m.deviceId === undefined);
        expect(unboundStates).toHaveLength(1);
        expect(unboundStates[0]).toEqual({ type: "state", taskId: ctx.taskId, status: "waiting" });
        expect(viewer.ws.readyState).toBe(WebSocket.OPEN);
        // Case 2: Shared device with task B running and a delivered callA2 for task A.
        // Record cursor BEFORE adding callA2 so earlier messages never satisfy the rebind wait prematurely.
        const rebindCursor = viewer.msgs.length;
        const ctxB = seedTask(f.app, { status: "running", botName: "助手B" });
        const callB = addComputerCall(f.app, ctxB, { deviceId: dev.id, status: "succeeded" });
        const callA2 = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "executing" });
        const viewerB = await connectViewer(f.origin, { taskId: ctxB.taskId, bearer: OWNER });
        const sharedStart = await until(() => dev.previewControls().find((c) => c.active === true && c.streamId !== start.streamId), "shared stream started");
        await until(() => viewer.msgs.slice(rebindCursor).some((m) => m.type === "state" && m.status === "waiting" && m.deviceId === dev.id), "viewer re-binds to device on new delivered call");
        const jpegA2 = makeJpeg(800, 600, 22);
        dev.send({
            type: "computer.frame",
            streamId: sharedStart.streamId,
            seq: 1,
            callId: callA2.callId,
            capturedAt: 1700000020000,
            window: { pid: 10, windowId: 20, app: "Safari", title: "TaskA2" },
            width: 800,
            height: 600,
            jpeg: jpegA2.toString("base64"),
        });
        await until(() => viewer.bins.length === 1, "viewer got frame for delivered callA2");
        expect(Buffer.from(decodeViewerFrame(viewer.bins[0]).jpeg).equals(jpegA2)).toBe(true);
        expect(viewerB.bins).toHaveLength(0);
        // Reject callA2: viewer A unbinds to waiting and clears cache while shared stream stays active for task B.
        f.app.store.run("UPDATE tool_calls SET status='rejected' WHERE id=?", callA2.callId);
        await until(() => viewer.msgs.filter((m) => m.type === "state" && m.status === "waiting" && m.deviceId === undefined).length === 2, "viewer A unbound again");
        await wait(80);
        expect(f.app.computerPreview.activeStreams).toBe(1);
        expect(dev.previewControls().some((c) => c.active === false && c.streamId === sharedStart.streamId)).toBe(false);
        // Task B keeps receiving live frames unaffected.
        const jpegB = makeJpeg(800, 600, 55);
        dev.send({
            type: "computer.frame",
            streamId: sharedStart.streamId,
            seq: 2,
            callId: callB.callId,
            capturedAt: 1700000030000,
            window: { pid: 11, windowId: 21, app: "Terminal", title: "TaskB" },
            width: 800,
            height: 600,
            jpeg: jpegB.toString("base64"),
        });
        await until(() => viewerB.bins.length === 1, "viewer B keeps receiving frames");
        expect(Buffer.from(decodeViewerFrame(viewerB.bins[0]).jpeg).equals(jpegB)).toBe(true);
        viewer.close();
        viewerB.close();
        await Promise.all([viewer.closed, viewerB.closed]);
    });
    it("enforces call provenance, ignores late onStep from old devices, requests resync on late join, and closes 1013 without ended", async () => {
        const f = await createFixture({ keepaliveMs: 500, recheckMs: 500, deviceResyncMinIntervalMs: 30 });
        const devA = await connectDevice(f.origin, f.api, { name: "MacA", computer: true, computerPreview: true });
        const devB = await connectDevice(f.origin, f.api, { name: "WinB", platform: "windows", computer: true, computerPreview: true });
        const ctx = seedTask(f.app, { status: "running" });
        const ctx2 = seedTask(f.app, { status: "running", botName: "助手2" });
        const callA = addComputerCall(f.app, ctx, { deviceId: devA.id, status: "succeeded", createdAt: 1000 });
        const execCall = addComputerCall(f.app, ctx, { deviceId: devB.id, toolName: "device.exec", status: "succeeded", createdAt: 1500 });
        const callB = addComputerCall(f.app, ctx, { deviceId: devB.id, status: "succeeded", createdAt: 2000 });
        const call2B = addComputerCall(f.app, ctx2, { deviceId: devB.id, status: "succeeded", createdAt: 2100 });
        const v = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        const v2 = await connectViewer(f.origin, { taskId: ctx2.taskId, bearer: OWNER });
        const startB = await until(() => devB.previewControls().find((c) => c.active === true), "devB stream start");
        await until(() => v.msgs.some((m) => m.type === "state" && m.deviceId === devB.id && m.devicePlatform === "windows"), "bound to WinB");
        // Wrong device callA and non-computer execCall arriving on devB MUST be dropped.
        devB.send({ type: "computer.frame", streamId: startB.streamId, seq: 1, callId: callA.callId, capturedAt: 100, window: { pid: 1, windowId: 2 }, width: 320, height: 240, jpeg: makeJpeg(320, 240, 1).toString("base64") });
        devB.send({ type: "computer.frame", streamId: startB.streamId, seq: 2, callId: execCall.callId, capturedAt: 101, window: { pid: 1, windowId: 2 }, width: 320, height: 240, jpeg: makeJpeg(320, 240, 2).toString("base64") });
        await wait(40);
        expect(v.bins).toHaveLength(0);
        // Late onStep from old devA updates history without switching viewer away from devB or attaching pointer.
        const lateStepCursor = v.msgs.length;
        f.app.computerPreview.onStep({ taskId: ctx.taskId, deviceId: devA.id, callId: callA.callId, args: { operation: "click" }, status: "done", at: 1050, pointer: { x: 0.5, y: 0.5 } });
        const lateStep = await until(() => v.msgs.slice(lateStepCursor).find((m) => m.type === "step" && m.callId === callA.callId), "late step delivered");
        expect(lateStep.type === "step" ? lateStep.pointer : "bad").toBeUndefined();
        expect(v.msgs.slice(lateStepCursor).some((m) => m.type === "state" && m.deviceId === devA.id)).toBe(false);
        // Close v while v2 keeps watching; reopen v -> Hub sends resync:true with bumped version on same streamId.
        const ctrlCountBeforeReopen = devB.previewControls().length;
        v.close();
        await v.closed;
        await until(() => {
            const latest = devB.previewControls().at(-1);
            return latest?.active === true && latest.allowedCallIds?.includes(call2B.callId) && !latest.allowedCallIds.includes(callB.callId);
        }, "allowedCallIds drops callB when v closes");
        const client = await f.login("TempSession");
        const vReopen = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: client.token });
        const resyncCtrl = await until(() => devB.previewControls().slice(ctrlCountBeforeReopen).find((c) => c.active === true && c.resync === true && c.allowedCallIds?.includes(callB.callId)), "resync requested on late rejoin");
        expect(resyncCtrl.streamId).toBe(startB.streamId);
        expect((resyncCtrl.version ?? 0) > (startB.version ?? 0)).toBe(true);
        // Multiple viewer-initiated resync requests within deviceResyncMinIntervalMs coalesce into a single resync:true.
        const beforeClientResync = devB.previewControls().length;
        vReopen.send({ type: "resync" });
        v2.send({ type: "resync" });
        await until(() => devB.previewControls().slice(beforeClientResync).some((c) => c.active === true && c.resync === true), "client resync forwarded");
        expect(devB.previewControls().slice(beforeClientResync).filter((c) => c.active === true && c.resync === true)).toHaveLength(1);
        // Frames for a delivered callId that is NOT in the stream's active allowedCallIds (e.g. removed after truncation) are dropped.
        const activeStream = f.app.computerPreview.streamsById.get(startB.streamId);
        const savedAllowed = new Set(activeStream.allowedCallIds);
        activeStream.allowedCallIds.delete(callB.callId);
        const binsBefore = vReopen.bins.length;
        devB.send({ type: "computer.frame", streamId: startB.streamId, seq: 99, callId: callB.callId, capturedAt: 199, window: { pid: 1, windowId: 2 }, width: 320, height: 240, jpeg: makeJpeg(320, 240, 99).toString("base64") });
        await wait(30);
        expect(vReopen.bins).toHaveLength(binsBefore);
        activeStream.allowedCallIds = savedAllowed;
        // Device-wide screen_locked with callB scrubs task 2's cached frame and pauses both tasks' viewers.
        const jpeg2 = makeJpeg(320, 240, 77);
        devB.send({ type: "computer.frame", streamId: startB.streamId, seq: 3, callId: call2B.callId, capturedAt: 102, window: { pid: 1, windowId: 2 }, width: 320, height: 240, jpeg: jpeg2.toString("base64") });
        await until(() => v2.bins.length === 1, "v2 cached frame received");
        devB.send({ type: "computer.preview.paused", streamId: startB.streamId, callId: callB.callId, reason: "screen_locked" });
        await until(() => v2.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "screen_locked"), "v2 paused on sibling screen_locked");
        const v2Late = await connectViewer(f.origin, { taskId: ctx2.taskId, bearer: OWNER });
        await until(() => v2Late.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "screen_locked"), "v2Late paused instead of stale frame");
        expect(v2Late.bins).toHaveLength(0);
        v2Late.close();
        await v2Late.closed;
        // Temporary closeSession sends close code 1013 WITHOUT a terminal ended/session_lost message.
        f.app.computerPreview.closeSession(client.sessionId, true);
        const tempClose = await vReopen.closed;
        expect(tempClose.code).toBe(1013);
        expect(vReopen.msgs.some((m) => m.type === "state" && m.status === "ended")).toBe(false);
        v2.close();
        await v2.closed;
    });
    it("scrubs cached frame only for matching callId on no_window and never replays frames outside allowedCallIds", async () => {
        const f = await createFixture({ keepaliveMs: 5_000, recheckMs: 5_000, deviceResyncMinIntervalMs: 30 });
        const dev = await connectDevice(f.origin, f.api, { name: "WinRevoke", platform: "windows", computer: true, computerPreview: true });
        const ctx = seedTask(f.app, { status: "running" });
        const callOld = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "succeeded", createdAt: 1000 });
        const callNew = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "succeeded", createdAt: 2000 });
        const v1 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        const start = await until(() => dev.previewControls().find((c) => c.active === true), "stream start");
        dev.send({
            type: "computer.frame",
            streamId: start.streamId,
            seq: 1,
            callId: callNew.callId,
            capturedAt: 100,
            window: { pid: 1, windowId: 2, app: "Notepad", title: "New" },
            width: 320,
            height: 240,
            jpeg: makeJpeg(320, 240, 11).toString("base64"),
        });
        await until(() => v1.bins.length === 1, "v1 received callNew frame");
        // Delayed no_window for an older callId must NOT scrub callNew's cached frame or pause v1.
        dev.send({ type: "computer.preview.paused", streamId: start.streamId, callId: callOld.callId, reason: "no_window" });
        await wait(30);
        expect(v1.msgs.some((m) => m.type === "state" && m.status === "paused")).toBe(false);
        const vCheck = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => vCheck.bins.length === 1, "vCheck still receives newer cached frame");
        vCheck.close();
        await vCheck.closed;
        // Matching no_window while callNew is allowed scrubs cache and pauses v1.
        dev.send({ type: "computer.preview.paused", streamId: start.streamId, callId: callNew.callId, reason: "no_window" });
        await until(() => v1.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "no_window"), "v1 paused on matching no_window");
        // Matching no_window when callNew is no longer in allowedCallIds transitions live viewer back to waiting.
        dev.send({
            type: "computer.frame",
            streamId: start.streamId,
            seq: 2,
            callId: callNew.callId,
            capturedAt: 200,
            window: { pid: 1, windowId: 2, app: "Notepad", title: "New2" },
            width: 320,
            height: 240,
            jpeg: makeJpeg(320, 240, 12).toString("base64"),
        });
        await until(() => v1.bins.length === 2, "v1 received second callNew frame");
        const activeStream = f.app.computerPreview.streamsById.get(start.streamId);
        activeStream.allowedCallIds.delete(callNew.callId);
        const waitCursor = v1.msgs.length;
        dev.send({ type: "computer.preview.paused", streamId: start.streamId, callId: callNew.callId, reason: "no_window" });
        await until(() => v1.msgs.slice(waitCursor).some((m) => m.type === "state" && m.status === "waiting"), "v1 moved to waiting on revoked disallowed callId");
        // Attach replay must re-check allowedCallIds, discard stale cached frame, and trigger resync instead of replaying it.
        activeStream.allowedCallIds.add(callNew.callId);
        dev.send({
            type: "computer.frame",
            streamId: start.streamId,
            seq: 3,
            callId: callNew.callId,
            capturedAt: 300,
            window: { pid: 1, windowId: 2, app: "Notepad", title: "New3" },
            width: 320,
            height: 240,
            jpeg: makeJpeg(320, 240, 13).toString("base64"),
        });
        await until(() => v1.bins.length === 3, "v1 received third callNew frame");
        await wait(40);
        activeStream.allowedCallIds.delete(callNew.callId);
        const ctrlCursor = dev.previewControls().length;
        const vLate = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => vLate.msgs.some((m) => m.type === "state" && m.status === "waiting"), "vLate waits instead of replaying disallowed cached frame");
        expect(vLate.bins).toHaveLength(0);
        await until(() => dev.previewControls().slice(ctrlCursor).some((c) => c.active === true && c.resync === true), "resync requested after discarding disallowed cached frame");
        vLate.close();
        v1.close();
        await Promise.all([vLate.closed, v1.closed]);
    });
    it("uses generation on no_window to scrub older cached frame when a newer target is revoked before its first frame, while keeping newer frames on delayed revocation", async () => {
        const f = await createFixture({ keepaliveMs: 5_000, recheckMs: 5_000, deviceResyncMinIntervalMs: 30 });
        const dev = await connectDevice(f.origin, f.api, { name: "WinGen", platform: "windows", computer: true, computerPreview: true });
        const ctx = seedTask(f.app, { status: "running" });
        const callA = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "succeeded", createdAt: 1000 });
        const callB = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "succeeded", createdAt: 2000 });
        const callC = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "succeeded", createdAt: 3000 });
        const v1 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        const start = await until(() => dev.previewControls().find((c) => c.active === true), "stream start");
        const activeStream = f.app.computerPreview.streamsById.get(start.streamId);
        // 1a. A sends frame (gen 1); B is revoked (gen 3) before sending any frame -> scrubs A and pauses v1 (no replay).
        dev.send({
            type: "computer.frame",
            streamId: start.streamId,
            seq: 1,
            callId: callA.callId,
            generation: 1,
            capturedAt: 100,
            window: { pid: 1, windowId: 2, app: "Notepad", title: "A" },
            width: 320,
            height: 240,
            jpeg: makeJpeg(320, 240, 1).toString("base64"),
        });
        await until(() => v1.bins.length === 1, "v1 received frame A");
        dev.send({ type: "computer.preview.paused", streamId: start.streamId, callId: callB.callId, generation: 3, reason: "no_window" });
        await until(() => v1.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "no_window"), "v1 paused when B revoked before first frame");
        const vAfterB = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => vAfterB.msgs.some((m) => m.type === "state" && m.status === "paused" && m.reason === "no_window"), "vAfterB does not receive stale A");
        expect(vAfterB.bins).toHaveLength(0);
        vAfterB.close();
        await vAfterB.closed;
        // 1b. Same when B is outside allowedCallIds -> scrubs A and moves v1 to waiting (no replay).
        dev.send({
            type: "computer.frame",
            streamId: start.streamId,
            seq: 2,
            callId: callA.callId,
            generation: 4,
            capturedAt: 200,
            window: { pid: 1, windowId: 2, app: "Notepad", title: "A2" },
            width: 320,
            height: 240,
            jpeg: makeJpeg(320, 240, 2).toString("base64"),
        });
        await until(() => v1.bins.length === 2, "v1 received frame A2");
        activeStream.allowedCallIds.delete(callB.callId);
        const waitCursor = v1.msgs.length;
        dev.send({ type: "computer.preview.paused", streamId: start.streamId, callId: callB.callId, generation: 6, reason: "no_window" });
        await until(() => v1.msgs.slice(waitCursor).some((m) => m.type === "state" && m.status === "waiting"), "v1 moved to waiting when disallowed B revoked");
        const vAfterB2 = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => vAfterB2.msgs.some((m) => m.type === "state" && m.status === "waiting"), "vAfterB2 waits without stale A2");
        expect(vAfterB2.bins).toHaveLength(0);
        vAfterB2.close();
        await vAfterB2.closed;
        // 2. C sends frame (gen 7); delayed no_window for older A (gen 5) arrives -> preserves C.
        dev.send({
            type: "computer.frame",
            streamId: start.streamId,
            seq: 3,
            callId: callC.callId,
            generation: 7,
            capturedAt: 300,
            window: { pid: 1, windowId: 3, app: "Notepad", title: "C" },
            width: 320,
            height: 240,
            jpeg: makeJpeg(320, 240, 3).toString("base64"),
        });
        await until(() => v1.bins.length === 3, "v1 received frame C");
        const afterCCursor = v1.msgs.length;
        dev.send({ type: "computer.preview.paused", streamId: start.streamId, callId: callA.callId, generation: 5, reason: "no_window" });
        await wait(30);
        expect(v1.msgs.slice(afterCCursor).some((m) => m.type === "state" && (m.status === "paused" || m.status === "waiting"))).toBe(false);
        const vCheckC = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => vCheckC.bins.length === 1, "vCheckC still receives newer cached frame C");
        vCheckC.close();
        v1.close();
        await Promise.all([vCheckC.closed, v1.closed]);
    });
    it("moves only a backpressured slow viewer stuck on A to waiting on delayed no_window(A) while keeping fast viewer and shared cache on C", async () => {
        const f = await createFixture({ keepaliveMs: 5_000, recheckMs: 5_000, deviceResyncMinIntervalMs: 30 });
        const dev = await connectDevice(f.origin, f.api, { name: "WinSlowFast", platform: "windows", computer: true, computerPreview: true });
        const ctx = seedTask(f.app, { status: "running" });
        const callA = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "succeeded", createdAt: 1000 });
        const callC = addComputerCall(f.app, ctx, { deviceId: dev.id, status: "succeeded", createdAt: 2000 });
        const vFast = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => vFast.msgs.length >= 1, "vFast attached");
        const vSlow = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => vSlow.msgs.length >= 1, "vSlow attached");
        const start = await until(() => dev.previewControls().find((c) => c.active === true), "stream start");
        dev.send({
            type: "computer.frame",
            streamId: start.streamId,
            seq: 1,
            callId: callA.callId,
            generation: 1,
            capturedAt: 100,
            window: { pid: 1, windowId: 2, app: "Notepad", title: "A" },
            width: 320,
            height: 240,
            jpeg: makeJpeg(320, 240, 1).toString("base64"),
        });
        await until(() => vFast.bins.length === 1 && vSlow.bins.length === 1, "both viewers received frame A");
        const serverSockets = Array.from(f.app.computerPreview.wss.clients);
        expect(serverSockets).toHaveLength(2);
        const slowServerWs = serverSockets[1];
        let fakeBuffered = PREVIEW_MAX_BUFFERED_BYTES + 1;
        Object.defineProperty(slowServerWs, "bufferedAmount", {
            configurable: true,
            get: () => fakeBuffered,
        });
        dev.send({
            type: "computer.frame",
            streamId: start.streamId,
            seq: 2,
            callId: callC.callId,
            generation: 3,
            capturedAt: 200,
            window: { pid: 1, windowId: 3, app: "Notepad", title: "C" },
            width: 320,
            height: 240,
            jpeg: makeJpeg(320, 240, 2).toString("base64"),
        });
        await until(() => vFast.bins.length === 2, "vFast received frame C");
        expect(vSlow.bins).toHaveLength(1);
        const fastCursor = vFast.msgs.length;
        const slowCursor = vSlow.msgs.length;
        dev.send({ type: "computer.preview.paused", streamId: start.streamId, callId: callA.callId, generation: 2, reason: "no_window" });
        await until(() => vSlow.msgs.slice(slowCursor).some((m) => m.type === "state" && m.status === "waiting"), "vSlow moved to waiting on delayed no_window(A)");
        await wait(30);
        expect(vFast.msgs.slice(fastCursor).some((m) => m.type === "state" && (m.status === "paused" || m.status === "waiting"))).toBe(false);
        const vLate = await connectViewer(f.origin, { taskId: ctx.taskId, bearer: OWNER });
        await until(() => vLate.bins.length === 1, "shared cache still replays frame C");
        expect(vLate.msgs.some((m) => m.type === "state" && m.status === "live" && m.title === "C")).toBe(true);
        fakeBuffered = 0;
        vLate.close();
        vFast.close();
        vSlow.close();
        await Promise.all([vLate.closed, vFast.closed, vSlow.closed]);
    });
    it("destroys pending upgrade sockets when hub.close() runs during async authorize", async () => {
        const f = await createFixture();
        let releaseAuth;
        const authStarted = new Promise((resolve) => {
            const orig = f.app.computerPreview.options.authorize;
            f.app.computerPreview.options.authorize = async (token) => {
                resolve();
                await new Promise((r) => { releaseAuth = r; });
                return orig(token);
            };
        });
        const ws = new WebSocket(viewerUrl(f.origin, "t1"), { headers: { Authorization: "Bearer " + OWNER } });
        cleanups.push(() => ws.terminate());
        const outcome = new Promise((resolve) => {
            ws.on("error", () => resolve("error"));
            ws.on("close", () => resolve("close"));
            ws.on("unexpected-response", (_req, res) => resolve(`http-${res.statusCode}`));
            ws.on("open", () => resolve("open"));
        });
        await authStarted;
        f.app.computerPreview.close();
        releaseAuth();
        const res = await outcome;
        expect(res).not.toBe("open");
        expect(f.app.computerPreview.size).toBe(0);
    });
});
