// Workbench queue (workbench plan section 3): the four user actions, consume
// pause after a stop, lost receipts, idempotent retries and two clients
// racing for the same entry. Everything runs against a disposable Core with a
// simulated device, the way the hub tests do; no real product is touched.
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it } from "vitest";
import { createPersonalApp } from "../index.ts";
import { CLI_FEATURES } from "../../../shared/cli-agents.ts";
import { CliAgentWorkbench } from "./workbench.ts";
const cleanups = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse())
    await cleanup(); });
const OWNER = "synthetic-workbench-owner";
const CAP = { version: 1, engines: ["claude", "codex", "zcode", "agy"], features: [...CLI_FEATURES], terminal: { name: "herdr-core", version: "0.1.21", ready: true } };
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(read, what = "condition", ms = 4000) {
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
function tempDir() {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-workbench-"));
    cleanups.push(() => {
        if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith("nex-workbench-"))
            throw Error("Unsafe cleanup");
        rmSync(root, { recursive: true, force: true });
    });
    return root;
}
async function fixture(tuning = { graceMs: 0, opTimeoutMs: 400 }) {
    const root = tempDir();
    const app = await createPersonalApp({ dir: root, key: randomBytes(32), token: OWNER, identity: false, memoryRuntime: false, hostDevice: false, cliAgents: tuning });
    cleanups.push(() => app.close());
    const call = async (route, data, method = "POST") => {
        const response = await fetch(app.origin + "/api/" + route, {
            headers: { Authorization: "Bearer " + OWNER, "Content-Type": "application/json" },
            ...(route.startsWith("cli-agents") && method === "GET" ? {} : { method }),
            ...(data !== undefined && method !== "GET" ? { body: JSON.stringify(data) } : {}),
        });
        return { status: response.status, data: await response.json() };
    };
    const get = async (route) => {
        const response = await fetch(app.origin + "/api/" + route, { headers: { Authorization: "Bearer " + OWNER } });
        return { status: response.status, data: await response.json() };
    };
    return { app, root, call, get };
}
const runningWire = (nativeId, extra = {}) => ({
    engine: "claude", nativeId, configDir: "C:/cfg", cwd: "C:/proj", title: "t " + nativeId,
    state: "running", liveIn: "nexbot", terminal: "hc://" + nativeId, lastActivityAt: 1000, ...extra,
});
async function connectDevice(f, name, features) {
    const pair = (await f.call("devices", { name })).data;
    const origin = f.app.origin.replace("http:", "ws:");
    const ws = new WebSocket(origin + "/dcp/v1/connect", { headers: { Authorization: "Bearer " + pair.token } });
    cleanups.push(() => ws.terminate());
    const device = {
        id: String(pair.deviceId), ws, msgs: [], seq: 0,
        onOp: (message) => {
            if (message.op === "send")
                return { ok: true, result: { turn: 1, started: true } };
            if (message.op === "steer")
                return { ok: true, result: { accepted: true } };
            if (message.op === "interrupt")
                return { ok: true, result: { outcome: "ok" } };
            if (message.op === "read")
                return { ok: true, result: { items: [], more: false } };
            return { ok: true, result: {} };
        },
        send: (message) => ws.send(JSON.stringify(message)),
        sessions(upserts, extra = {}) {
            device.send({ type: "cli.sessions", full: extra.full ?? false, upserts, removes: extra.removes ?? [], seq: extra.seq ?? ++device.seq });
        },
        turn(nativeId, turn, engine = "claude") {
            device.send({ type: "cli.turn", ref: `${engine}:${nativeId}`, turn, endedAt: Date.now(), reason: "end" });
        },
        ops: (op) => device.msgs.filter((m) => m.type === "cli.op" && (!op || m.op === op)),
        kill: () => ws.terminate(),
    };
    ws.on("message", (raw, isBinary) => {
        if (isBinary)
            return;
        const message = JSON.parse(raw.toString());
        device.msgs.push(message);
        if (message.type === "cli.op") {
            const reply = device.onOp(message);
            if (reply)
                device.send({ type: "cli.reply", opId: message.opId, ...reply });
        }
    });
    const failed = new Promise((_, reject) => ws.on("error", reject));
    ws.on("open", () => ws.send(JSON.stringify({
        type: "hello", policyVersion: 1, read: true, exec: true, computer: false, platform: "macos",
        identity: { hostname: name, supported: ["device.info"] }, cliAgents: features ? { ...CAP, features: [...features] } : CAP,
    })));
    await Promise.race([until(() => device.msgs.find((m) => m.type === "bound"), "bound"), failed]);
    return device;
}
const keyOf = (device, nativeId, engine = "claude") => `${device.id}:${engine}:${nativeId}`;
let serial = 0;
const ids = { client: () => "cm-" + ++serial, request: () => "rq-" + ++serial };
/** The workbench routes of one fixture, against one device's session. */
async function sessionOn(f, device, nativeId, state = "running", engine = "claude") {
    const key = keyOf(device, nativeId, engine);
    device.sessions([runningWire(nativeId, { state, engine })], { full: true });
    await until(() => f.app.cliHub.list().sessions.some((s) => s.key === key), "session listed");
    return key;
}
it("recovers tracked or handoff claims only and never replays a steer as a normal send", async () => {
    const { app } = await fixture();
    const { store, cliHub } = app;
    app.cliWorkbench.close();
    const at = Date.now();
    for (const id of ["untracked", "steer", "tracked", "revision", "compact", "handoff", "handoff-steer"]) {
        const key = "dev:claude:" + id;
        store.insert("cli_agent_workbench", {
            id, session_key: key, created_at: at, updated_at: at,
            pending_handoff_json: id.startsWith("handoff") ? store.encrypt("{}") : null,
        });
        store.insert("cli_agent_outbox", {
            id, workbench_id: id, session_key: key, seq: id === "compact" ? 0 : 1,
            delivery: id.endsWith("steer") ? "steer" : "queue", status: "claimed",
            client_message_id: id, request_id: id, body: store.encrypt(JSON.stringify({ text: "继续" })),
            op_id: id === "tracked" ? "op1" : null, revises_message_id: id === "revision" ? "old" : null,
            created_at: at, updated_at: at,
        });
    }
    const restarted = new CliAgentWorkbench(cliHub, store);
    cleanups.push(() => restarted.close());
    const status = (id) => store.get("SELECT status FROM cli_agent_outbox WHERE id=?", id)?.status;
    expect(status("untracked")).toBe("claimed");
    expect(status("steer")).toBe("claimed");
    expect(status("handoff")).toBe("pending");
    for (const id of ["tracked", "revision", "compact", "handoff-steer"]) {
        expect(status(id)).toBe("uncertain");
        expect(store.get("SELECT pause_reason FROM cli_agent_queue_state WHERE workbench_id=?", id)?.pause_reason).toBe("uncertain");
    }
});
describe("regenerate a live prompt", () => {
    it("binds one device operation to the original item and deduplicates a lost HTTP reply", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "regenerate");
        const key = await sessionOn(f, device, "live");
        const input = { key, delivery: "send", text: "更新后的问题", clientMessageId: ids.client(), requestId: ids.request(), revisesMessageId: "u1" };
        const reply = await f.call("cli-agents/regenerate", input);
        expect(reply.data).toMatchObject({ status: "sent", queued: false });
        expect((await f.call("cli-agents/regenerate", input)).data.messageId).toBe(reply.data.messageId);
        const otherClient = { ...input, clientMessageId: ids.client(), requestId: ids.request() };
        expect((await f.call("cli-agents/regenerate", otherClient)).data.code).toBe("turn_changed");
        expect(device.ops("send").map(m => m.args)).toEqual([{ ref: "claude:live", text: input.text, regenerateFrom: "u1", clientMessageId: input.clientMessageId }]);
        expect(device.ops("interrupt")).toHaveLength(0);
    });
    it.each([true, false])("replays an unconfirmed receipt without another interruption (held=%s)", async (held) => {
        const f = await fixture();
        const device = await connectDevice(f, "held-revision");
        const key = await sessionOn(f, device, "live");
        const input = { key, delivery: "send", text: "改写", clientMessageId: ids.client(), requestId: ids.request(), revisesMessageId: "u1" };
        const receipt = { delivery: "unconfirmed", ...(held ? { held: true } : {}) };
        device.onOp = () => ({ ok: true, result: { turn: 0, started: false, ...receipt } });
        for (let i = 0; i < 2; i++) {
            expect((await f.call("cli-agents/regenerate", input)).data).toMatchObject({ status: "sent", ...receipt });
        }
        expect(device.ops("send")).toHaveLength(1);
    });
    it("withdraws a late rejection instead of offering an ordinary queue retry", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "late-revision");
        const key = await sessionOn(f, device, "live");
        const input = { key, delivery: "send", text: "改写", clientMessageId: ids.client(), requestId: ids.request(), revisesMessageId: "u1" };
        device.onOp = () => ({ ok: false, error: { code: "unknown" } });
        const { data } = await f.call("cli-agents/regenerate", input);
        expect(data.status).toBe("uncertain");
        device.turn("live", 1);
        await until(() => f.app.cliHub.lastTurn(key)?.turn === 1);
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.entries[0]?.status).toBe("uncertain");
        f.app.cliHub.fromDevice(device.id, { type: "cli.reply", opId: data.operationId, ok: false, error: { code: "turn_changed" } });
        expect((await f.call("cli-agents/regenerate", input)).data.status).toBe("withdrawn");
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.entries.some(entry => entry.id === data.messageId)).toBe(false);
        expect(device.ops("send")).toHaveLength(1);
    });
    it("does not enqueue a stale prompt even when the device is busy", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "expired");
        const key = await sessionOn(f, device, "other");
        const input = { key, delivery: "send", text: "不要排队", clientMessageId: ids.client(), requestId: ids.request(), revisesMessageId: "old" };
        const handle = device.onOp;
        device.onOp = message => message.op === "send" ? { ok: false, error: { code: "busy" } } : handle(message);
        expect((await f.call("cli-agents/regenerate", input)).data.code).toBe("busy");
        expect((await f.call("cli-agents/regenerate", input)).data.status).toBe("withdrawn");
        expect(device.ops("send")).toHaveLength(1);
        expect((await f.call("cli-agents/regenerate", { ...input, delivery: "queue" })).status).toBe(400);
    });
});
describe("native context compaction", () => {
    it("orders one compact before queued text, waits for a native receipt and never steers it", async () => {
        const f = await fixture({ graceMs: 0, opTimeoutMs: 4000 });
        const device = await connectDevice(f, "compact");
        const key = await sessionOn(f, device, "compact1");
        const handle = device.onOp;
        device.onOp = message => message.op === "compact" ? undefined : handle(message);
        await f.call("cli-agents/send", { key, text: "next", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        const input = { key, requestId: ids.request(), instructions: "保留\n设计决定" };
        const queued = await f.call("cli-agents/compact", input);
        expect(queued.status).toBe(200);
        const [entry, next] = queued.data.queue.entries;
        expect(entry).toMatchObject({ status: "pending", command: "compact", text: "/compact 保留 设计决定" });
        expect(next.text).toBe("next");
        expect((await f.call("cli-agents/compact", input)).data.queue).toEqual(queued.data.queue);
        expect((await f.call("cli-agents/compact", { ...input, requestId: ids.request() })).data.code).toBe("busy");
        const action = { entryId: entry.id, expectedVersion: entry.version };
        expect((await f.call("cli-agents/queue/steer", action)).data.code).toBe("invalid");
        expect((await f.call("cli-agents/queue/edit", { ...action, text: "not a command" })).data.code).toBe("invalid");
        expect(device.ops("compact")).toHaveLength(0);
        device.sessions([runningWire("compact1", { state: "idle" })]);
        device.turn("compact1", 1);
        const op = await until(() => device.ops("compact")[0]);
        expect(op.args).toEqual({ ref: "claude:compact1", instructions: "保留 设计决定", requestedAt: entry.createdAt });
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.entries[0].status).toBe("claimed");
        expect(device.ops("send")).toHaveLength(0);
        device.send({ type: "cli.reply", opId: op.opId, ok: true, result: { skipped: false } });
        await until(() => device.ops("send").length);
        expect(device.ops("send").map(m => m.args.text)).toEqual(["next"]);
        expect((await f.call("cli-agents/compact", input)).data.queue.entries.some((e) => e.command)).toBe(false);
        expect(device.ops("compact")).toHaveLength(1);
    });
    it.each(["busy", "read_only", "unknown"])("only holds messages behind a compact with unresolved delivery (%s)", async (code) => {
        const f = await fixture();
        const device = await connectDevice(f, "compact-refused");
        const key = await sessionOn(f, device, "refused");
        const handle = device.onOp;
        device.onOp = m => m.op === "compact" ? { ok: false, error: { code, message: "private terminal output" } } : handle(m);
        const queue = () => f.app.cliWorkbench.queueForSessionKey(key);
        await f.call("cli-agents/compact", { key, requestId: ids.request() });
        await f.call("cli-agents/send", { key, text: "next", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        device.sessions([runningWire("refused", { state: "idle" })]);
        const row = await until(() => queue()?.entries.find(e => e.status === "failed" || e.status === "uncertain"));
        expect(row.errorMessage).not.toBe("private terminal output");
        if (code === "unknown") {
            expect(queue()).toMatchObject({ paused: true, pauseReason: "uncertain" });
            expect(device.ops("send")).toHaveLength(0);
        }
        else {
            await until(() => device.ops("send")[0]);
            expect(queue()?.paused).toBe(false);
            expect(device.ops("send").map(m => m.args.text)).toEqual(["next"]);
            expect(row).toMatchObject({ command: "compact", status: "failed", errorCode: code });
        }
        expect(device.ops("compact")).toHaveLength(1);
        expect(device.ops("interrupt")).toHaveLength(0);
    });
    it.each(["busy", "unknown"])("keeps a user stop in effect after a %s compact reply", async (code) => {
        const f = await fixture({ graceMs: 0, opTimeoutMs: 4000 });
        const device = await connectDevice(f, "compact-stop");
        const key = await sessionOn(f, device, "stoppable", "idle");
        const handle = device.onOp;
        device.onOp = m => m.op === "compact" ? undefined : handle(m);
        await f.call("cli-agents/compact", { key, requestId: ids.request() });
        const op = await until(() => device.ops("compact")[0]);
        await f.call("cli-agents/send", { key, text: "later", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        await f.call("cli-agents/interrupt", { key, requestId: ids.request() });
        device.send({ type: "cli.reply", opId: op.opId, ok: false, error: { code } });
        const queue = () => f.app.cliWorkbench.queueForSessionKey(key);
        await until(() => queue()?.entries.some(e => e.status === (code === "busy" ? "failed" : "uncertain")));
        expect(queue()).toMatchObject({ paused: true, pauseReason: "stopped" });
        expect(device.ops("send")).toHaveLength(0);
    });
    it("clears a legacy failed compact pause on restart without releasing old messages", async () => {
        const { app } = await fixture();
        const { store, cliHub } = app;
        app.cliWorkbench.close();
        const at = Date.now();
        for (const id of ["alone", "pending", "failed", "uncertain"]) {
            const key = "dev:claude:" + id;
            store.insert("cli_agent_workbench", { id, session_key: key, created_at: at, updated_at: at });
            store.insert("cli_agent_queue_state", {
                workbench_id: id, session_key: key, paused: 1, pause_reason: "failed", updated_at: at,
            });
            for (const seq of id === "alone" ? [0] : [0, 1]) {
                store.insert("cli_agent_outbox", {
                    id: id + seq, workbench_id: id, session_key: key, seq, status: seq === 0 ? "failed" : id,
                    client_message_id: id + seq, request_id: id + seq, delivery: "queue", created_at: at, updated_at: at,
                    body: store.encrypt(JSON.stringify({ text: seq === 0 ? "/compact" : "later" })),
                });
            }
        }
        const restarted = new CliAgentWorkbench(cliHub, store);
        cleanups.push(() => restarted.close());
        expect(restarted.queueForWorkbench("alone").paused).toBe(false);
        for (const id of ["pending", "failed", "uncertain"])
            expect(restarted.queueForWorkbench(id).paused).toBe(true);
    });
    it("lets either client cancel or retry, never retrying an uncertain delivery", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "manual");
        const key = await sessionOn(f, device, "compact2", "waiting");
        const request = () => f.call("cli-agents/compact", { key, requestId: ids.request() });
        const entry = (await request()).data.queue.entries[0];
        expect((await f.call("cli-agents/queue/withdraw", { entryId: entry.id, expectedVersion: entry.version })).status).toBe(200);
        await request();
        const queue = () => f.app.cliWorkbench.queueForSessionKey(key);
        const handle = device.onOp;
        device.onOp = m => m.op === "compact" ? { ok: false, error: { code: "read_only" } } : handle(m);
        device.sessions([runningWire("compact2", { state: "idle" })]);
        const failed = await until(() => queue()?.entries.find(e => e.status === "failed"));
        expect(device.ops("compact")).toHaveLength(1);
        device.onOp = m => m.op === "compact" ? { ok: false, error: { code: "unknown" } } : handle(m);
        const retry = { key, requestId: ids.request(), retryEntryId: failed.id, expectedVersion: failed.version };
        expect((await f.call("cli-agents/compact", retry)).status).toBe(200);
        const uncertain = await until(() => queue()?.entries.find(e => e.status === "uncertain"));
        expect((await f.call("cli-agents/compact", { ...retry, requestId: ids.request(), retryEntryId: uncertain.id, expectedVersion: uncertain.version })).data.code).toBe("conflict");
        expect((await f.call("cli-agents/queue/withdraw", { entryId: uncertain.id, expectedVersion: uncertain.version })).status).toBe(200);
        expect(queue()).toMatchObject({ entries: [], paused: false });
        expect(device.ops("compact")).toHaveLength(2);
    });
    it("refuses external channels and unsupported engines rather than sending literal text", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "outside");
        device.sessions([runningWire("external", { liveIn: "background", terminal: undefined, sendVia: "inbox" }), runningWire("other", { engine: "agy" })], { full: true });
        await until(() => f.app.cliHub.list().sessions.length === 2);
        for (const session of f.app.cliHub.list().sessions) {
            expect((await f.call("cli-agents/compact", { key: session.key, requestId: ids.request() })).status).not.toBe(200);
        }
        expect(device.ops("compact")).toHaveLength(0);
        expect(device.ops("send")).toHaveLength(0);
    });
});
describe("queue delivery", () => {
    it.each(["human", "supervisor", "team:run:worker", "bot:helper"])("pins only human recovery to the original terminal (%s)", async (actor) => {
        const f = await fixture();
        const device = await connectDevice(f, "recovery");
        const key = await sessionOn(f, device, "interrupted");
        await f.app.cliWorkbench.submit(actor, key, { text: "next", delivery: "queue", requestId: ids.request(), clientMessageId: ids.client() });
        device.sessions([runningWire("interrupted", { state: "stopped", liveIn: undefined, terminal: undefined })]);
        if (actor === "human") {
            const op = await until(() => device.ops("send")[0]);
            expect(op.args).toMatchObject({ ref: "claude:interrupted", text: "next", recoverTerminal: "hc://interrupted" });
        }
        else {
            await until(() => f.app.cliWorkbench.queueForSessionKey(key)?.paused);
            expect(device.ops("send")).toHaveLength(0);
        }
        expect(device.ops("interrupt")).toHaveLength(0);
    });
    it("moves intact pasted blocks with edits to the typed text, but drops changed blocks", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "paste-edit");
        const key = await sessionOn(f, device, "edit");
        const card = "示例".repeat(120);
        const queued = await f.app.cliWorkbench.submit("human", key, {
            text: `a\n\n${card}`, delivery: "queue", clientMessageId: ids.client(), requestId: ids.request(),
            pasteRanges: [{ start: 3, length: card.length }],
        });
        const edited = f.app.cliWorkbench.editEntry({ entryId: queued.messageId, expectedVersion: queued.version }, `abc\n\n${card}`);
        expect(edited.pasteRanges).toEqual([{ start: 5, length: card.length }]);
        const changed = f.app.cliWorkbench.editEntry({ entryId: edited.id, expectedVersion: edited.version }, "abc\n\n新内容");
        expect(changed.pasteRanges).toBeUndefined();
    });
    it("keeps paste boundaries through queue delivery, native line endings and transcript reloads", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "paste");
        const key = await sessionOn(f, device, "paste");
        const card = "   示例🙂\r\n" + "x".repeat(240);
        const text = `看下\n\n${card}`;
        const pasteRanges = [{ start: 4, length: card.length }];
        const input = { key, text, delivery: "queue", clientMessageId: ids.client(), requestId: ids.request(), pasteRanges };
        expect((await f.call("cli-agents/send", { ...input, pasteRanges: [{ start: -1, length: 4 }] })).status).toBe(400);
        expect((await f.call("cli-agents/send", input)).data.queued).toBe(true);
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.entries[0]).toMatchObject({ text, pasteRanges });
        const hub = f.app.cliHub;
        const previous = { kind: "user", id: "earlier", text, ts: Date.now() };
        hub.fromDevice(device.id, { type: "cli.items", ref: "claude:paste", items: [previous] });
        device.sessions([runningWire("paste", { state: "idle" })]);
        device.turn("paste", 1);
        const op = await until(() => device.ops("send")[0]);
        expect(op.args.text).toBe(text);
        expect(op.args).not.toHaveProperty("pasteRanges");
        const item = { kind: "user", id: "native", text: text.replace("\r\n", "\n"), ts: Date.now() };
        const sameWords = { ...item, id: "later", ts: item.ts + 1 };
        hub.fromDevice(device.id, { type: "cli.items", ref: "claude:paste", items: [previous, item, sameWords] });
        const expected = { ...item, pasteRanges: [{ start: 4, length: card.length - 1 }] };
        expect(hub.cachedPage(key).items).toEqual([previous, expected, sameWords]);
        device.onOp = () => ({ ok: true, result: { items: [sameWords, item], more: false } });
        expect((await hub.items("human", key)).items).toEqual([sameWords, expected]);
    });
    it("keeps paste boundaries from a computer with a slow clock, and after AGY renames the message", async () => {
        const f = await fixture();
        const hub = f.app.cliHub;
        for (const engine of ["claude", "agy"]) {
            const device = await connectDevice(f, `slow-${engine}`);
            const key = await sessionOn(f, device, `slow-${engine}`, "idle", engine);
            const card = "x".repeat(240), text = `看下\n\n${card}`, pasteRanges = [{ start: 4, length: card.length }];
            expect((await f.call("cli-agents/send", { key, text, clientMessageId: ids.client(), requestId: ids.request(), pasteRanges })).status).toBe(200);
            const item = { kind: "user", id: "temporary", text, ts: Date.now() - 4_500 };
            const push = (items, removeIds) => hub.fromDevice(device.id, { type: "cli.items", ref: `${engine}:slow-${engine}`, items, ...(removeIds ? { removeIds } : {}) });
            push([item]);
            expect(hub.cachedPage(key).items).toEqual([{ ...item, pasteRanges }]);
            if (engine !== "agy")
                continue;
            const native = { ...item, id: "agy:12" };
            push([native], ["temporary"]);
            push([native]);
            expect(hub.cachedPage(key).items).toEqual([{ ...native, pasteRanges }]);
        }
    });
    it("queues while a turn runs and dispatches in order after each turn ends", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "queue");
        const key = await sessionOn(f, device, "q1", "running");
        const updates = [];
        cleanups.push(f.app.cliHub.onQueue((message) => { if (message.type === "queue" && message.queue.sessionKey === key)
            updates.push(message.queue); }));
        const clientMessageId = ids.client();
        const b = await f.call("cli-agents/send", { key, text: "B", delivery: "queue", clientMessageId, requestId: ids.request() });
        expect(b.status).toBe(200);
        expect(b.data).toMatchObject({ queued: true, status: "pending" });
        const c = await f.call("cli-agents/send", { key, text: "C", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        expect(c.data.queued).toBe(true);
        await wait(60);
        expect(device.ops("send")).toHaveLength(0);
        expect(updates.map((queue) => queue.entries.map((entry) => [entry.text, entry.status]))).toEqual([
            [["B", "pending"]], [["B", "pending"], ["C", "pending"]],
        ]);
        // turn 1 ends: the device reports idle and the turn end, then B goes
        device.sessions([runningWire("q1", { state: "idle" })]);
        device.turn("q1", 1);
        await until(() => device.ops("send").length >= 1, "first dispatch");
        expect(device.ops("send")[0].args.text).toBe("B");
        expect(device.ops("send")[0].args.ref).toBe("claude:q1");
        expect(updates.flatMap(queue => queue.entries)).toContainEqual(expect.objectContaining({
            id: b.data.messageId, clientMessageId, delivery: "queue", status: "claimed",
        }));
        // B started turn 2: the device reports running, so C keeps waiting
        device.sessions([runningWire("q1")]);
        await wait(60);
        expect(device.ops("send")).toHaveLength(1);
        // only the end of turn 2 releases C
        device.sessions([runningWire("q1", { state: "idle" })]);
        device.turn("q1", 2);
        await until(() => device.ops("send").length >= 2, "second dispatch");
        expect(device.ops("send")[1].args.text).toBe("C");
    });
    it("keeps a Claude change with its queued message, including after edits, and never steers it", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "settings-queue");
        const key = await sessionOn(f, device, "settings", "running");
        const claudeSettings = { model: "sonnet", effort: "high" };
        const request = { key, text: "before", claudeSettings, delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() };
        const { data } = await f.call("cli-agents/send", request);
        expect(data.status).toBe("pending");
        expect((await f.call("cli-agents/send", { ...request, claudeSettings: { effort: "low" } })).status).toBe(409);
        const edit = f.app.cliWorkbench.editEntry({ entryId: data.messageId, expectedVersion: data.version }, "after");
        await expect(f.app.cliWorkbench.steerEntry({ entryId: edit.id, expectedVersion: edit.version })).rejects.toMatchObject({ code: "busy" });
        expect(device.ops("send")).toHaveLength(0);
        device.sessions([runningWire("settings", { state: "idle" })]);
        device.turn("settings", 1);
        const op = await until(() => device.ops("send")[0]);
        expect(op.args).toMatchObject({ ref: "claude:settings", text: "after", claudeSettings });
        expect(device.ops("send")).toHaveLength(1);
    });
    it("does not deadlock the queued message behind a queued /effort or /model switch even when the device reports started=true", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "effort-queue");
        const key = await sessionOn(f, device, "q-effort", "running");
        await f.call("cli-agents/send", { key, text: "/effort xhigh", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        await f.call("cli-agents/send", { key, text: "这里如果没有就不要渲染", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        // Current turn ends: `/effort xhigh` goes first (and mock returns started=true without a turn.end),
        // yet the real queued message right behind it must dispatch immediately without waiting forever.
        device.sessions([runningWire("q-effort", { state: "idle" })]);
        device.turn("q-effort", 1);
        await until(() => device.ops("send").length >= 2, "both /effort and queued message dispatched");
        expect(device.ops("send").map((op) => op.args.text)).toEqual(["/effort xhigh", "这里如果没有就不要渲染"]);
    });
    it("releases the ACP queue only for the matching turn, even when it finishes before the receipt", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "agy-queue");
        const nativeId = "c75d00aa-0000-4000-8000-000000000001";
        const key = keyOf(device, nativeId, "agy");
        const wire = runningWire(nativeId, { engine: "agy", sendVia: "acp", liveIn: "background", terminal: undefined });
        device.sessions([wire], { full: true });
        await until(() => f.app.cliHub.session(key), "ACP session listed");
        const reply = device.onOp;
        device.onOp = (message) => {
            if (message.op !== "send")
                return reply(message);
            const turn = device.ops("send").length + 1;
            if (turn === 2)
                device.turn(nativeId, 1, "agy");
            if (turn === 3)
                device.turn(nativeId, 3, "agy");
            return { ok: true, result: { turn, started: true } };
        };
        for (const text of ["B", "C", "D"]) {
            const result = await f.call("cli-agents/send", { key, text, delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
            expect(result.data.status).toBe("pending");
        }
        device.sessions([{ ...wire, state: "idle" }]);
        await until(() => f.app.cliHub.lastTurn(key)?.turn === 1, "previous turn ended during dispatch");
        await wait(60);
        expect(device.ops("send").map((op) => op.args.text)).toEqual(["B"]);
        device.turn(nativeId, 1, "agy");
        await wait(60);
        expect(device.ops("send").map((op) => op.args.text)).toEqual(["B"]);
        device.turn(nativeId, 2, "agy");
        await until(() => device.ops("send").length === 3, "ACP queue released");
        expect(device.ops("send").map((op) => op.args.text)).toEqual(["B", "C", "D"]);
    });
    it("rejects a plain send to a running session and keeps the queue out of a stopped one", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "busy");
        const key = await sessionOn(f, device, "s1", "running");
        const busy = await f.call("cli-agents/send", { key, text: "直接发", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() });
        expect(busy.status).toBe(409);
        expect(busy.data.code).toBe("busy");
        const queued = await f.call("cli-agents/send", { key, text: "排队", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        expect(queued.data.queued).toBe(true);
        // the user stops the session: the queue pauses before the interrupt leaves
        const stop = await f.call("cli-agents/interrupt", { key, requestId: ids.request() });
        expect(stop.status).toBe(200);
        device.sessions([runningWire("s1", { state: "idle" })]);
        device.turn("s1", 1);
        await until(() => device.ops("interrupt").length === 1, "interrupt dispatched");
        await wait(60);
        expect(device.ops("send")).toHaveLength(0);
        const queue = await f.get("cli-agents/queue?key=" + encodeURIComponent(key));
        expect(queue.data.queue.paused).toBe(true);
        expect(queue.data.queue.pauseReason).toBe("stopped");
        expect(queue.data.queue.entries.map((e) => e.text)).toEqual(["排队"]);
        // resuming hands the head to the device
        await f.call("cli-agents/queue/resume", { key });
        await until(() => device.ops("send").length === 1, "resumed dispatch");
        expect(device.ops("send")[0].args.text).toBe("排队");
    });
    it("does not leave a stale stopped pause behind when stopping with an empty queue or after withdrawing the last queued entry", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "empty-stop");
        const key = await sessionOn(f, device, "s2", "running");
        // stop while nothing is queued: once interrupt settles, queue is not left paused
        expect((await f.call("cli-agents/interrupt", { key, requestId: ids.request() })).status).toBe(200);
        const afterEmptyStop = await f.get("cli-agents/queue?key=" + encodeURIComponent(key));
        expect(afterEmptyStop.data.queue.paused).toBe(false);
        // queuing on a later running turn does not show "队列已暂停（已停止）" and dispatches when idle
        const queued = await f.call("cli-agents/send", { key, text: "下一条", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        expect(queued.data.queued).toBe(true);
        const duringRun = await f.get("cli-agents/queue?key=" + encodeURIComponent(key));
        expect(duringRun.data.queue.paused).toBe(false);
        // stop while an entry IS queued pauses it, and withdrawing the last entry clears the stopped pause
        expect((await f.call("cli-agents/interrupt", { key, requestId: ids.request() })).status).toBe(200);
        const pausedQueue = await f.get("cli-agents/queue?key=" + encodeURIComponent(key));
        expect(pausedQueue.data.queue.paused).toBe(true);
        expect(pausedQueue.data.queue.pauseReason).toBe("stopped");
        expect((await f.call("cli-agents/queue/withdraw", { entryId: queued.data.messageId, expectedVersion: queued.data.version })).status).toBe(200);
        const afterWithdraw = await f.get("cli-agents/queue?key=" + encodeURIComponent(key));
        expect(afterWithdraw.data.queue.paused).toBe(false);
    });
    it("tells the page whether a session outside nex_bot's terminals showed the message arrive", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "outside");
        const key = keyOf(device, "o1");
        device.sessions([runningWire("o1", { state: "idle", liveIn: "desktop", terminal: undefined, sendVia: "inbox" })], { full: true });
        await until(() => f.app.cliHub.list().sessions.find((s) => s.key === key)?.sendVia === "inbox", "outside session listed");
        let delivery = "unconfirmed";
        device.onOp = (message) => message.op === "send" ? { ok: true, result: { turn: 0, started: false, delivery } } : { ok: true, result: {} };
        const held = await f.call("cli-agents/send", { key, text: "能部署了吗", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() });
        expect(held.status).toBe(200);
        expect(held.data).toMatchObject({ status: "sent", delivery: "unconfirmed" });
        delivery = "confirmed";
        const seen = await f.call("cli-agents/send", { key, text: "再问一次", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() });
        expect(seen.data).toMatchObject({ status: "confirmed", delivery: "confirmed" });
    });
    it("returns a native queue receipt on both send routes without confirming a turn or replaying the entry", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "native-queue");
        const key = `${device.id}:codex:queued`;
        device.sessions([runningWire("queued", { engine: "codex", state: "idle" })], { full: true });
        await until(() => f.app.cliHub.list().sessions.find(s => s.key === key), "Codex session listed");
        const result = { turn: 0, started: false, delivery: "unconfirmed", nativeQueued: true };
        device.onOp = () => ({ ok: true, result });
        expect((await f.call("cli-agents/send", { key, text: "hello" })).data).toEqual(result);
        const submit = { key, text: "next", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() };
        expect((await f.call("cli-agents/send", submit)).data).toMatchObject({ ...result, status: "sent", queued: false });
        expect((await f.call("cli-agents/send", submit)).data).toMatchObject({ status: "sent", nativeQueued: true, queued: false, delivery: "unconfirmed" });
        expect(device.ops("send")).toHaveLength(2);
    });
    it("holds the Codex queue behind every pending card, then wakes without an idle transition", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "codex-approvals");
        const key = keyOf(device, "held", "codex"), ref = "codex:held";
        device.sessions([runningWire("held", { engine: "codex", state: "idle" })], { full: true });
        await until(() => f.app.cliHub.session(key));
        device.send({ type: "cli.request", ref, id: "q", kind: "question", tool: "request_user_input_async", summary: "OS?",
            questions: [{ question: "OS?", options: [{ label: "Android" }] }], expiresAt: Date.now() + 60_000 });
        device.send({ type: "cli.request", ref, id: "p", kind: "permission", tool: "shell", summary: "pwd", expiresAt: Date.now() + 60_000 });
        await until(() => f.app.cliHub.requests(key).length === 2);
        const queued = { key, text: "next", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() };
        await f.call("cli-agents/send", queued);
        device.send({ type: "cli.request.resolved", id: "p", by: "terminal" });
        await until(() => f.app.cliHub.requests(key).length === 1);
        expect(device.ops("send")).toHaveLength(0);
        device.send({ type: "cli.request.resolved", id: "q", by: "terminal" });
        await until(() => device.ops("send").length === 1);
        await f.call("cli-agents/send", queued);
        expect(device.ops("send").map(op => op.args.text)).toEqual(["next"]);
    });
    it("repumps Codex after an input lock that outlives the idle event", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "codex-locked");
        const key = keyOf(device, "locked", "codex");
        device.sessions([runningWire("locked", { engine: "codex", state: "idle" })], { full: true });
        await until(() => f.app.cliHub.session(key));
        device.onOp = () => undefined;
        const first = f.app.cliHub.send("owner", key, "initial");
        const pending = await until(() => device.ops("send")[0]);
        await f.call("cli-agents/send", { key, text: "after", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        expect(device.ops("send")).toHaveLength(1);
        device.onOp = () => ({ ok: true, result: { turn: 1, started: true } });
        device.send({ type: "cli.reply", opId: pending.opId, ok: true, result: { turn: 0, started: false } });
        await first;
        await until(() => device.ops("send").length === 2);
        expect(device.ops("send").map(op => op.args.text)).toEqual(["initial", "after"]);
    });
    it("persists only fixed Codex blockers, drops them on edit, and never revives a withdrawn entry", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "codex-blocked");
        const key = keyOf(device, "blocked", "codex");
        device.sessions([runningWire("blocked", { engine: "codex", state: "idle" })], { full: true });
        await until(() => f.app.cliHub.session(key));
        let message = "Codex 输入框可能有草稿";
        device.onOp = () => ({ ok: false, error: { code: "read_only", message } });
        const request = { key, text: "keep this", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() };
        await f.call("cli-agents/send", request);
        const queue = () => f.app.cliWorkbench.queueForSessionKey(key);
        await until(() => queue()?.pauseReason === "failed");
        const failed = queue().entries[0];
        expect(failed).toMatchObject({ text: request.text, status: "failed", errorCode: "read_only", errorMessage: message });
        const edited = f.app.cliWorkbench.editEntry({ entryId: failed.id, expectedVersion: failed.version }, "new draft");
        expect(edited.errorMessage).toBeUndefined();
        f.app.cliWorkbench.withdrawEntry({ entryId: failed.id, expectedVersion: edited.version });
        message = "private screen text";
        await f.call("cli-agents/send", { key, text: "second", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() });
        expect(queue()?.entries).toHaveLength(1);
        expect(queue()?.entries[0].errorMessage).toBeUndefined();
        expect((await f.call("cli-agents/send", request)).data.status).toBe("withdrawn");
        expect(device.ops("send").map(op => op.args.text)).toEqual(["keep this", "second"]);
    });
    it("steers a running turn and sends normally after that turn ends", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "steer");
        const key = await sessionOn(f, device, "t1", "running");
        const steer = await f.call("cli-agents/send", { key, text: "补一句", delivery: "steer", clientMessageId: ids.client(), requestId: ids.request() });
        expect(steer.status).toBe(200);
        expect(steer.data.status).toBe("sent");
        await until(() => device.ops("steer").length === 1, "steer dispatched");
        expect(device.ops("steer")[0].args.text).toBe("补一句");
        device.sessions([runningWire("t1", { state: "idle", terminal: "hc://t1", liveIn: "nexbot" })]);
        await until(() => f.app.cliHub.list().sessions.find((s) => s.key === key)?.state === "idle", "idle");
        const late = await f.call("cli-agents/send", { key, text: "晚了", delivery: "steer", clientMessageId: ids.client(), requestId: ids.request() });
        expect(late.status).toBe(200);
        await until(() => device.ops("send").length === 1, "late guide sent normally");
        expect(device.ops("send")[0].args.text).toBe("晚了");
    });
    it("replaces a pending Claude question with a queued instruction without typing into the terminal", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "question-steer");
        const key = await sessionOn(f, device, "q1", "waiting");
        device.send({
            type: "cli.request", ref: "claude:q1", id: "question-1", kind: "question", tool: "AskUserQuestion", summary: "Which color?",
            questions: [{ question: "Which color?", options: [{ label: "red" }, { label: "blue" }] }], expiresAt: Date.now() + 60_000,
        });
        await until(() => f.app.cliHub.requests(key).length === 1, "question stored");
        const queued = (await f.call("cli-agents/send", { key, text: "Use green", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() })).data;
        const selection = { entryId: queued.messageId, expectedVersion: queued.version };
        const stale = await f.call("cli-agents/steer-waiting", { ...selection, questionId: "other-question" });
        expect(stale.data.code).toBe("turn_changed");
        const interrupt = await f.call("cli-agents/steer-waiting", { ...selection, interruptWaiting: true });
        expect(interrupt.data.code).toBe("turn_changed");
        expect(device.ops("answer")).toHaveLength(0);
        expect(device.ops("interrupt")).toHaveLength(0);
        const steered = await f.call("cli-agents/steer-waiting", { ...selection, questionId: "question-1" });
        expect(steered.data.entry.status).toBe("sent");
        expect(device.ops("answer")).toHaveLength(1);
        expect(device.ops("answer")[0].args).toMatchObject({ id: "question-1", decision: "deny", message: expect.stringContaining("Use green") });
        expect(f.app.cliHub.requests(key)).toHaveLength(0);
        expect(device.ops("steer")).toHaveLength(0);
        expect(device.ops("send")).toHaveLength(0);
    });
    it("steers directly against the current question while leaving permissions untouched", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "direct-question-steer");
        const key = await sessionOn(f, device, "q2", "running");
        device.send({
            type: "cli.request", ref: "claude:q2", id: "permission-1", kind: "permission", tool: "Bash",
            summary: "Run a command", expiresAt: Date.now() + 60_000,
        });
        await until(() => f.app.cliHub.requests(key).length === 1, "permission stored");
        const message = { key, text: "Use green", clientMessageId: ids.client(), requestId: ids.request() };
        const blocked = await f.call("cli-agents/steer-waiting", { ...message, questionId: "permission-1" });
        expect(blocked.data.code).toBe("turn_changed");
        expect(device.ops("answer")).toHaveLength(0);
        device.send({ type: "cli.request.resolved", id: "permission-1", by: "terminal" });
        device.send({
            type: "cli.request", ref: "claude:q2", id: "question-2", kind: "question", tool: "AskUserQuestion", summary: "Which color?",
            questions: [{ question: "Which color?", options: [{ label: "red" }, { label: "blue" }] }], expiresAt: Date.now() + 60_000,
        });
        await until(() => f.app.cliHub.requests(key)[0]?.id === "question-2", "question stored");
        const steered = await f.call("cli-agents/steer-waiting", { ...message, questionId: "question-2" });
        expect(steered.data.status).toBe("sent");
        expect(device.ops("answer")[0].args).toMatchObject({ id: "question-2", decision: "deny", message: expect.stringContaining("Use green") });
        expect(device.ops("steer")).toHaveLength(0);
    });
    it("sends guidance after interrupting a waiting terminal when no interactive request exists", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "wait-steer");
        const key = await sessionOn(f, device, "w1", "waiting");
        let interrupted = false;
        device.onOp = (message) => {
            if (message.op === "interrupt")
                return { ok: true, result: { outcome: interrupted ? "interrupted" : "unknown" } };
            if (message.op === "send")
                return { ok: true, result: { turn: 2, started: true } };
            return { ok: true, result: {} };
        };
        const queued = (await f.call("cli-agents/send", { key, text: "New direction", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() })).data;
        const selection = { entryId: queued.messageId, expectedVersion: queued.version };
        const implicit = await f.call("cli-agents/queue/steer", selection);
        expect(implicit.data.code).toBe("turn_changed");
        expect(device.ops("interrupt")).toHaveLength(0);
        const held = await f.call("cli-agents/steer-waiting", { ...selection, interruptWaiting: true });
        expect(held.data.entry.status).toBe("pending");
        expect(device.ops("send")).toHaveLength(0);
        interrupted = true;
        const steered = await f.call("cli-agents/steer-waiting", { ...selection, expectedVersion: held.data.entry.version, interruptWaiting: true });
        expect(steered.data.entry.status).toBe("sent");
        expect(device.ops("interrupt")).toHaveLength(2);
        expect(device.ops("send").map((op) => op.args.text)).toEqual(["New direction"]);
    });
    it("keeps a guide that could not follow the interrupt as the next message, without an error, and sends it once the session is idle", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "wait-steer-retry");
        const key = await sessionOn(f, device, "w2", "waiting");
        let sends = 0;
        device.onOp = (message) => {
            if (message.op === "interrupt")
                return { ok: true, result: { outcome: "interrupted" } };
            if (message.op === "send")
                return ++sends === 1 ? { ok: false, error: { code: "busy" } } : { ok: true, result: { turn: 3, started: true } };
            return { ok: true, result: {} };
        };
        const queued = (await f.call("cli-agents/send", { key, text: "New direction", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() })).data;
        const held = await f.call("cli-agents/steer-waiting", { entryId: queued.messageId, expectedVersion: queued.version, interruptWaiting: true });
        expect(held.status).toBe(200);
        expect(held.data.entry.status).toBe("pending");
        device.sessions([runningWire("w2", { state: "idle" })]);
        await until(() => device.ops("send").length === 2, "sent from the queue once the session is idle");
        expect(device.ops("send").map((op) => op.args.text)).toEqual(["New direction", "New direction"]);
    });
    it("steers the edited queue entry only at its current version", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "queue-steer");
        const key = await sessionOn(f, device, "queue-steer");
        const queued = (await f.call("cli-agents/send", { key, text: "原文", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() })).data;
        const edited = await f.call("cli-agents/queue/edit", { entryId: queued.messageId, expectedVersion: queued.version, text: "修订后的指令" });
        expect(edited.status).toBe(200);
        const stale = await f.call("cli-agents/queue/steer", { entryId: queued.messageId, expectedVersion: queued.version });
        expect(stale.status).toBe(409);
        expect(device.ops("steer")).toHaveLength(0);
        const steered = await f.call("cli-agents/queue/steer", { entryId: queued.messageId, expectedVersion: edited.data.entry.version });
        expect(steered.data.entry.status).toBe("sent");
        expect(device.ops("steer").map((op) => op.args.text)).toEqual(["修订后的指令"]);
    });
});
describe("idempotency and races", () => {
    it("reads a lost receipt by both IDs without exposing the message or dispatching again", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "read-receipt");
        const key = await sessionOn(f, device, "receipt", "idle");
        const input = { key, text: "private message", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() };
        const sent = await f.call("cli-agents/send", input);
        const receipt = (requestId, clientMessageId) => f.get("cli-agents/send-receipt?" + new URLSearchParams({ key, requestId, clientMessageId }));
        const found = await receipt(input.requestId, input.clientMessageId);
        expect(found.status).toBe(200);
        expect(found.data.messageId).toBe(sent.data.messageId);
        expect(JSON.stringify(found.data)).not.toContain(input.text);
        expect((await receipt(ids.request(), input.clientMessageId)).status).toBe(404);
        expect((await receipt(input.requestId, ids.client())).status).toBe(404);
        expect((await f.call("cli-agents/send", input)).data.messageId).toBe(sent.data.messageId);
        expect(device.ops("send")).toHaveLength(1);
    });
    it("reuses the queued entry if the device reports the turn ended during steering", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "late-guide");
        const key = await sessionOn(f, device, "race", "running");
        const queued = await f.call("cli-agents/send", { key, text: "补充", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        const entry = { entryId: queued.data.messageId, expectedVersion: queued.data.version };
        const defaultOp = device.onOp;
        device.onOp = message => message.op === "steer" ? { ok: false, error: { code: "turn_changed" } } : defaultOp(message);
        const guide = await f.call("cli-agents/queue/steer", entry);
        expect(guide.status).toBe(200);
        expect(guide.data.entry).toMatchObject({ id: entry.entryId, status: "pending" });
        device.sessions([runningWire("race", { state: "idle" })]);
        await until(() => device.ops("send").length === 1, "ordinary send");
        expect((await f.call("cli-agents/queue/steer", entry)).status).toBe(200);
        expect(device.ops("send").map(op => op.args.text)).toEqual(["补充"]);
    });
    it("returns the first entry for a repeated clientMessageId and conflicts on a changed requestId shape", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "double");
        const key = await sessionOn(f, device, "d1", "running");
        const requestId = ids.request();
        const first = await f.call("cli-agents/send", { key, text: "一次", delivery: "queue", clientMessageId: "same-cm", requestId });
        const repeat = await f.call("cli-agents/send", { key, text: "一次", delivery: "queue", clientMessageId: "same-cm", requestId });
        expect(repeat.data.messageId).toBe(first.data.messageId);
        const entries = (await f.get("cli-agents/queue?key=" + encodeURIComponent(key))).data.queue.entries;
        expect(entries).toHaveLength(1);
        const reshaped = await f.call("cli-agents/send", { key, text: "换了内容", delivery: "queue", clientMessageId: "other-cm", requestId });
        expect(reshaped.status).toBe(409);
        expect(reshaped.data.code).toBe("conflict");
    });
    it("lets two clients race for one entry: the first edit wins, the second is told", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "race");
        const key = await sessionOn(f, device, "r1", "running");
        const entry = (await f.call("cli-agents/send", { key, text: "B", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() })).data;
        const queue = (await f.get("cli-agents/queue?key=" + encodeURIComponent(key))).data.queue;
        const queued = queue.entries.find((e) => e.id === entry.messageId);
        const editA = await f.call("cli-agents/queue/edit", { entryId: queued.id, expectedVersion: queued.version, text: "B2" });
        expect(editA.status).toBe(200);
        expect(editA.data.entry.text).toBe("B2");
        const editB = await f.call("cli-agents/queue/edit", { entryId: queued.id, expectedVersion: queued.version, text: "B3" });
        expect(editB.status).toBe(409);
        expect(editB.data.code).toBe("conflict");
        // the winner is what the device eventually receives
        device.sessions([runningWire("r1", { state: "idle" })]);
        device.turn("r1", 1);
        await until(() => device.ops("send").length === 1, "dispatched");
        expect(device.ops("send")[0].args.text).toBe("B2");
    });
    it("withdraws a queued entry and never dispatches it", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "withdraw");
        const key = await sessionOn(f, device, "w1", "running");
        const entry = (await f.call("cli-agents/send", { key, text: "B", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() })).data;
        const queue = (await f.get("cli-agents/queue?key=" + encodeURIComponent(key))).data.queue;
        const queued = queue.entries.find((e) => e.id === entry.messageId);
        const gone = await f.call("cli-agents/queue/withdraw", { entryId: queued.id, expectedVersion: queued.version });
        expect(gone.status).toBe(200);
        expect(gone.data.entry.status).toBe("withdrawn");
        device.sessions([runningWire("w1", { state: "idle" })]);
        device.turn("w1", 1);
        await wait(80);
        expect(device.ops("send")).toHaveLength(0);
        expect((await f.get("cli-agents/queue?key=" + encodeURIComponent(key))).data.queue.entries).toHaveLength(0);
    });
});
describe("uncertain outcomes", () => {
    it("keeps an ambiguous Codex paste paused through retries and malformed late replies; a late queue ACK is not a turn", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "codex-receipt");
        const key = keyOf(device, "target", "codex");
        device.sessions([runningWire("target", { engine: "codex", state: "idle", sendVia: "terminal" })], { full: true });
        await until(() => f.app.cliHub.session(key), "managed Codex");
        const unconfirmed = { turn: 0, started: false, delivery: "unconfirmed" };
        device.onOp = () => ({ ok: true, result: unconfirmed });
        const request = { key, text: "once", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() };
        const { data } = await f.call("cli-agents/send", request);
        expect(data.status).toBe("uncertain");
        const entry = () => f.app.cliWorkbench.queueForSessionKey(key)?.entries[0];
        const reply = (fields) => f.app.cliHub.fromDevice(device.id, { type: "cli.reply", opId: data.operationId, ...fields });
        for (const fields of [{ ok: false, error: { code: "unknown" } }, { ok: true, result: {} }, { ok: true, result: unconfirmed }]) {
            reply(fields);
            f.app.cliWorkbench.reconcileUncertainForSession(key);
            expect(entry()?.status).toBe("uncertain");
            expect((await f.call("cli-agents/send", request)).data.status).toBe("uncertain");
        }
        expect(f.app.cliWorkbench.queueForSessionKey(key)).toMatchObject({ paused: true, pauseReason: "uncertain" });
        reply({ ok: true, result: { ...unconfirmed, nativeQueued: true } });
        expect(entry()?.status).toBe("sent");
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.paused).toBe(false);
        expect((await f.call("cli-agents/send", request)).data).toMatchObject({ status: "sent", nativeQueued: true, delivery: "unconfirmed" });
        expect(device.ops("send")).toHaveLength(1);
    });
    it("never turns an older failed + unknown op into a retryable Codex entry", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "old-unknown");
        const key = keyOf(device, "unknown", "codex");
        device.sessions([runningWire("unknown", { engine: "codex", state: "idle" })], { full: true });
        await until(() => f.app.cliHub.session(key));
        device.onOp = () => ({ ok: false, error: { code: "unknown" } });
        const request = { key, text: "ambiguous", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() };
        const { data } = await f.call("cli-agents/send", request);
        expect(data.status).toBe("uncertain");
        f.app.store.run("UPDATE cli_agent_ops SET status='failed',error_code='unknown' WHERE id=?", data.operationId);
        expect(f.app.cliWorkbench.reconcileUncertainForSession(key)).toBe(false);
        expect((await f.call("cli-agents/send", request)).data.status).toBe("uncertain");
        expect(device.ops("send")).toHaveLength(1);
    });
    it("marks a dispatch whose receipt never came uncertain and never re-sends it", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "receipt");
        const key = await sessionOn(f, device, "u1", "idle");
        let answered = false;
        device.onOp = (message) => {
            if (message.op === "send" && !answered)
                return undefined; // stay silent: the receipt is lost
            return { ok: true, result: {} };
        };
        const sent = await f.call("cli-agents/send", { key, text: "丢了回执", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() });
        expect(sent.data.status).toBe("uncertain");
        const queue = (await f.get("cli-agents/queue?key=" + encodeURIComponent(key))).data.queue;
        expect(queue.paused).toBe(true);
        expect(queue.pauseReason).toBe("uncertain");
        // a second queued entry stays behind the uncertain head
        const next = await f.call("cli-agents/send", { key, text: "排队的", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        expect(next.data.queued).toBe(true);
        device.turn("u1", 9);
        device.sessions([runningWire("u1", { state: "waiting" })]);
        device.sessions([runningWire("u1", { state: "running" })]);
        await until(() => f.app.cliHub.session(key)?.state === "running");
        device.sessions([runningWire("u1", { state: "idle" })]);
        await until(() => f.app.cliHub.session(key)?.state === "idle");
        const retained = f.app.cliWorkbench.queueForSessionKey(key);
        expect(retained).toMatchObject({ paused: true, pauseReason: "uncertain" });
        expect(retained.entries.map(entry => entry.status)).toEqual(["uncertain", "pending"]);
        expect(device.ops("send")).toHaveLength(1);
        // the device answers the op late; resume settles the head from the op row
        answered = true;
        const opId = queue.entries.find((e) => e.status === "uncertain").id;
        device.send({ type: "cli.reply", opId: sent.data.operationId, ok: true, result: { turn: 0, started: false } });
        await f.call("cli-agents/queue/resume", { key });
        await until(() => {
            const view = f.app.cliWorkbench.queueForWorkbench(queue.workbenchId);
            return view.entries.find((e) => e.id === opId)?.status === "sent";
        }, "uncertain settled from the op row");
        await until(() => device.ops("send").length === 2, "next entry after reconcile");
        expect(device.ops("send")[1].args.text).toBe("排队的");
    });
    it("allows withdrawing an uncertain entry to clear the pause and unblock later queued entries", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "withdraw-uncertain");
        const key = keyOf(device, "wu1", "codex");
        device.sessions([runningWire("wu1", { engine: "codex", state: "idle", sendVia: "terminal" })], { full: true });
        await until(() => f.app.cliHub.session(key));
        let first = true;
        device.onOp = (message) => {
            if (message.op === "send" && first) {
                first = false;
                return { ok: false, error: { code: "unknown" } };
            }
            return { ok: true, result: { turn: 1, started: false } };
        };
        const sent = await f.call("cli-agents/send", { key, text: "卡住的引导", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() });
        expect(sent.data.status).toBe("uncertain");
        await f.call("cli-agents/send", { key, text: "下一条排队", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        const queue = f.app.cliWorkbench.queueForSessionKey(key);
        expect(queue.paused).toBe(true);
        expect(queue.pauseReason).toBe("uncertain");
        const uncertain = queue.entries.find((e) => e.status === "uncertain");
        device.sessions([runningWire("wu1", { engine: "codex", state: "running", sendVia: "terminal" })]);
        await until(() => f.app.cliHub.session(key)?.state === "running");
        device.sessions([runningWire("wu1", { engine: "codex", state: "idle", sendVia: "terminal" })]);
        await until(() => f.app.cliHub.session(key)?.state === "idle");
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.paused).toBe(true);
        expect(device.ops("send")).toHaveLength(1);
        const withdrawn = await f.call("cli-agents/queue/withdraw", { entryId: uncertain.id, expectedVersion: uncertain.version });
        expect(withdrawn.status).toBe(200);
        expect(withdrawn.data.entry.status).toBe("withdrawn");
        await until(() => device.ops("send").length === 2, "next queued entry dispatched after withdrawing uncertain head");
        expect(device.ops("send")[1].args.text).toBe("下一条排队");
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.paused).toBe(false);
    });
    it("does not silently send a protected Codex steer at idle; keeps the same queue entry for manual retry", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "steer-draft");
        const key = keyOf(device, "draft", "codex");
        device.sessions([runningWire("draft", { engine: "codex", state: "running", sendVia: "terminal" })], { full: true });
        await until(() => f.app.cliHub.session(key));
        const send = { key, text: "same", clientMessageId: ids.client(), requestId: ids.request(), delivery: "queue" };
        const { data } = await f.call("cli-agents/send", send);
        const action = { entryId: data.messageId, expectedVersion: data.version };
        expect((await f.call("cli-agents/queue/steer", { ...action, expectedTurnId: "stale" })).data.code).toBe("turn_changed");
        const message = "Codex 输入框可能有草稿";
        device.onOp = () => ({ ok: false, error: { code: "read_only", message } });
        const failed = (await f.call("cli-agents/queue/steer", action)).data.entry;
        expect(failed).toMatchObject({ id: data.messageId, status: "failed", errorMessage: message });
        device.sessions([runningWire("draft", { engine: "codex", state: "idle", sendVia: "terminal" })]);
        await until(() => f.app.cliHub.session(key)?.state === "idle");
        expect((await f.call("cli-agents/send", send)).data.status).toBe("failed");
        expect(device.ops("send")).toHaveLength(0);
        expect(device.ops("steer")).toHaveLength(1);
        device.onOp = () => ({ ok: true, result: { turn: 2, started: true, delivery: "confirmed" } });
        await f.call("cli-agents/queue/edit", { entryId: failed.id, expectedVersion: failed.version, text: "same" });
        await f.call("cli-agents/queue/resume", { key });
        await until(() => device.ops("send").length === 1);
        expect(device.ops("send")[0].args.clientMessageId).toBe(send.clientMessageId);
    });
    it("keeps an uncertain steer withdrawable across turns without pausing an empty queue", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "steer-unknown");
        const key = keyOf(device, "sr1", "codex");
        device.sessions([runningWire("sr1", { engine: "codex", state: "running", sendVia: "terminal" })], { full: true });
        await until(() => f.app.cliHub.session(key));
        device.onOp = () => ({ ok: false, error: { code: "unknown" } });
        const steered = await f.call("cli-agents/send", { key, text: "引导一下", delivery: "steer", clientMessageId: ids.client(), requestId: ids.request() });
        expect(steered.data.status).toBe("uncertain");
        const before = f.app.cliWorkbench.queueForSessionKey(key);
        expect(before.paused).toBe(false);
        expect(before.entries.map((e) => e.status)).toEqual(["uncertain"]);
        for (const state of ["waiting", "running"]) {
            device.sessions([runningWire("sr1", { engine: "codex", state, sendVia: "terminal" })]);
            await until(() => f.app.cliHub.session(key)?.state === state);
            expect(f.app.cliWorkbench.queueForSessionKey(key)?.entries.map((e) => e.status)).toEqual(["uncertain"]);
        }
        device.turn("sr1", 1, "codex");
        device.sessions([runningWire("sr1", { engine: "codex", state: "idle", sendVia: "terminal" })]);
        await until(() => f.app.cliHub.session(key)?.state === "idle");
        expect(f.app.cliWorkbench.queueForSessionKey(key)).toEqual(before);
        const entry = before.entries[0];
        const result = await f.call("cli-agents/queue/withdraw", { entryId: entry.id, expectedVersion: entry.version });
        expect(result.data.entry.status).toBe("withdrawn");
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.entries).toEqual([]);
        expect(device.ops("steer")).toHaveLength(1);
    });
    it("keeps same-text Codex items separate until the matching steer operation confirms delivery", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "steer-transcript-reconcile");
        const key = keyOf(device, "sr2", "codex");
        const ref = "codex:sr2";
        device.sessions([runningWire("sr2", { engine: "codex", state: "running", sendVia: "terminal" })], { full: true });
        await until(() => f.app.cliHub.session(key));
        // Older duplicate message already present in transcript before steer must never reconcile the steer.
        device.send({ type: "cli.items", ref, items: [{ kind: "user", id: "u-old", ts: Date.now() - 1000, text: "为啥需要单独标签表?" }] });
        device.onOp = (message) => message.op === "steer" ? { ok: false, error: { code: "unknown" } } : { ok: true, result: { turn: 1, started: false } };
        const next = await f.call("cli-agents/send", { key, text: "下一条排队", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        expect(next.data.status).toBe("pending");
        const steered = await f.call("cli-agents/send", { key, text: "为啥需要\n单独标签表?", delivery: "steer", clientMessageId: ids.client(), requestId: ids.request() });
        expect(steered.data.status).toBe("uncertain");
        expect(f.app.cliWorkbench.queueForSessionKey(key)).toMatchObject({ paused: true, pauseReason: "uncertain" });
        // Replaying the pre-existing duplicate must keep the steer uncertain and paused.
        device.send({ type: "cli.items", ref, reset: true, items: [{ kind: "user", id: "u-old", ts: Date.now() - 1000, text: "为啥需要单独标签表?" }] });
        await wait(30);
        expect(f.app.cliWorkbench.queueForSessionKey(key)).toMatchObject({ paused: true, pauseReason: "uncertain" });
        // A fresh same-text item can be a different question reply. The device's
        // original operation must confirm delivery before releasing the queue.
        device.send({ type: "cli.items", ref, items: [{ kind: "user", id: "u-new", ts: Date.now(), text: "为啥需要单独标签表?" }] });
        await until(() => f.app.cliHub.recentItems(key, 30).some(item => item.id === "u-new"));
        expect(f.app.cliWorkbench.queueForSessionKey(key)).toMatchObject({ paused: true, pauseReason: "uncertain" });
        expect(device.ops("steer")).toHaveLength(1);
        device.send({ type: "cli.reply", opId: steered.data.operationId, ok: true, result: { accepted: true, delivery: "confirmed" } });
        await until(() => f.app.cliWorkbench.queueForSessionKey(key)?.paused === false, "steer op receipt");
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.entries.map((e) => [e.text, e.status])).toEqual([["下一条排队", "pending"]]);
        // When the turn finishes, the pending entry auto-dispatches.
        device.sessions([runningWire("sr2", { engine: "codex", state: "idle", sendVia: "terminal" })]);
        await until(() => device.ops("send").length === 1, "queued message dispatched after idle");
        expect(device.ops("send")[0].args.text).toBe("下一条排队");
    });
    it("releases unnumbered awaitingTurnEnd on running -> idle transition even when cli.turn is missed, and retries idle busy dispatches", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "auto-pump-recovery");
        const key = await sessionOn(f, device, "q-recover", "running");
        let sendCalls = 0;
        device.onOp = (message) => {
            if (message.op !== "send")
                return { ok: true, result: {} };
            sendCalls += 1;
            if (sendCalls === 2)
                return { ok: false, error: { code: "busy" } };
            return { ok: true, result: { turn: sendCalls, started: true } };
        };
        await f.call("cli-agents/send", { key, text: "第一条", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        await f.call("cli-agents/send", { key, text: "第二条", delivery: "queue", clientMessageId: ids.client(), requestId: ids.request() });
        // Turn 1 ends -> 第一条 dispatches (started=true, awaitingTurnEnd set).
        device.sessions([runningWire("q-recover", { state: "idle" })]);
        await until(() => device.ops("send").length === 1, "first queued entry dispatched");
        // Stale idle before running must NOT release 第二条.
        device.sessions([runningWire("q-recover", { state: "idle" })]);
        await wait(50);
        expect(device.ops("send")).toHaveLength(1);
        // Session runs then flips back to idle WITHOUT cli.turn -> 第二条 tries, hits busy, then auto-retries while idle.
        device.sessions([runningWire("q-recover", { state: "running" })]);
        await until(() => f.app.cliHub.session(key)?.state === "running");
        device.sessions([runningWire("q-recover", { state: "idle" })]);
        await until(() => device.ops("send").length === 3, "second queued entry retried and dispatched after busy");
        expect(device.ops("send").map((op) => op.args.text)).toEqual(["第一条", "第二条", "第二条"]);
    });
});
describe("workbench tree", () => {
    it("creates a fork under its parent, renames it and refuses a grandchild fork", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "tree");
        const key = await sessionOn(f, device, "p1", "idle");
        const branchRequest = ids.request();
        const branch = await f.call("cli-agents/sessions/branch", { parentKey: key, requestId: branchRequest, title: "目录树（fork）" });
        expect(branch.status).toBe(200);
        expect(branch.data.parentId).toBe(branch.data.id === undefined ? null : branch.data.parentId);
        const same = await f.call("cli-agents/sessions/branch", { parentKey: key, requestId: branchRequest, title: "目录树（fork）" });
        expect(same.data.id).toBe(branch.data.id);
        const grand = await f.call("cli-agents/sessions/branch", { parentId: branch.data.id, requestId: ids.request(), title: "孙会话" });
        expect(grand.status).toBe(200);
        const great = await f.call("cli-agents/sessions/branch", { parentId: grand.data.id, requestId: ids.request(), title: "太深了" });
        expect(great.status).toBe(400);
        const rename = await f.call("cli-agents/sessions/rename", { id: branch.data.id, expectedVersion: branch.data.version, title: "改名后" });
        expect(rename.data.session.title).toBe("改名后");
        const stale = await f.call("cli-agents/sessions/rename", { id: branch.data.id, expectedVersion: branch.data.version, title: "再改" });
        expect(stale.status).toBe(409);
        const list = (await f.get("cli-agents")).data;
        expect(list.workbench.map((s) => s.title).sort()).toEqual(["", "孙会话", "改名后"]);
        const tree = list.workbench;
        expect(tree.find((s) => s.id === grand.data.id)?.parentId).toBe(branch.data.id);
    });
    it("natively archives, restores and deletes sessions on the device with children re-parented", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "lifecycle");
        const key = await sessionOn(f, device, "l1", "idle");
        const child = await f.call("cli-agents/sessions/branch", { parentKey: key, requestId: ids.request(), title: "子" });
        const parent = (await f.get("cli-agents")).data.workbench.find((s) => s.sessionKey === key);
        const archived = await f.call("cli-agents/sessions/archive", { id: parent.id, expectedVersion: parent.version });
        expect(archived.status).toBe(200);
        expect(archived.data.session.archived).toBe(true);
        expect(device.ops("archive")).toHaveLength(1);
        expect(device.ops("archive")[0].args).toEqual({ ref: "claude:l1", archived: true });
        expect(f.app.cliHub.list().sessions.find((s) => s.key === key)?.archived).toBe(true);
        const restored = await f.call("cli-agents/sessions/restore", { id: parent.id, expectedVersion: archived.data.session.version });
        expect(restored.status).toBe(200);
        expect(restored.data.session.archived).toBe(false);
        expect(device.ops("archive")).toHaveLength(2);
        expect(device.ops("archive")[1].args).toEqual({ ref: "claude:l1", archived: false });
        expect(f.app.cliHub.list().sessions.find((s) => s.key === key)?.archived).toBeUndefined();
        const deleted = await f.call("cli-agents/sessions/delete", { id: parent.id, expectedVersion: restored.data.session.version });
        expect(deleted.status).toBe(200);
        expect(device.ops("delete")).toHaveLength(1);
        expect(device.ops("delete")[0].args).toEqual({ ref: "claude:l1" });
        const list = (await f.get("cli-agents")).data;
        expect(list.workbench.find((s) => s.id === parent.id)).toBeUndefined();
        expect(list.workbench.find((s) => s.id === child.data.id)?.parentId).toBeNull();
        // the native session was genuinely removed on the device and dropped from Core
        expect(f.app.cliHub.list().sessions.some((s) => s.key === key)).toBe(false);
    });
    it("refuses archiving or deleting when the device is offline", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "offline-manage");
        const key = await sessionOn(f, device, "o1", "idle");
        device.kill();
        await until(() => f.app.cliHub.list().devices.find((d) => d.id === device.id)?.online === false, "device offline");
        expect((await f.call("cli-agents/sessions/archive", { key })).status).toBe(409);
        expect((await f.call("cli-agents/sessions/delete", { key })).status).toBe(409);
    });
    it("archives and renames a session the workbench never touched, by its native key", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "by-key");
        const key = await sessionOn(f, device, "k1", "idle");
        expect((await f.get("cli-agents")).data.workbench.find((s) => s.sessionKey === key)).toBeUndefined();
        const archived = await f.call("cli-agents/sessions/archive", { key });
        expect(archived.status).toBe(200);
        expect(archived.data.session.archived).toBe(true);
        const renamed = await f.call("cli-agents/sessions/rename", { key, title: "新名字" });
        expect(renamed.data.session).toMatchObject({ title: "新名字", archived: true });
        // a stale version given with the key is still checked
        const stale = await f.call("cli-agents/sessions/restore", { key, expectedVersion: 1 });
        expect(stale.status).toBe(409);
        // an id without its version stays a request error
        expect((await f.call("cli-agents/sessions/restore", { id: renamed.data.session.id })).status).toBe(400);
        const rows = (await f.get("cli-agents")).data.workbench.filter((s) => s.sessionKey === key);
        expect(rows).toHaveLength(1);
    });
    it("answers the Git card for a computer whose executor predates the git op", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "old-executor");
        const key = await sessionOn(f, device, "g1", "idle");
        device.onOp = (message) => message.op === "git" ? { ok: false, error: { code: "invalid" } } : { ok: true, result: {} };
        const git = await f.get("cli-agents/sessions/git?key=" + encodeURIComponent(key));
        expect(git.status).toBe(200);
        expect(git.data).toEqual({ source: "failed", error: "电脑端版本过旧，升级后可查看更改" });
    });
});
describe("workbench start", () => {
    it("starts a session in a device worktree and binds the pending branch row to it", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "worktree");
        const key = await sessionOn(f, device, "p1", "idle");
        const branch = await f.call("cli-agents/sessions/branch", { parentKey: key, requestId: ids.request(), title: "新分支" });
        device.onOp = (message) => {
            if (message.op === "start") {
                device.sessions([runningWire("child1", { state: "idle" })]);
                return { ok: true, result: { ref: "claude:child1", terminal: "hc://child1", cwd: message.args.worktree ? "C:/trees/child" : message.args.cwd } };
            }
            return { ok: true, result: {} };
        };
        const started = await f.call("cli-agents/start", {
            deviceId: device.id, engine: "claude", cwd: "C:/proj", worktreeBranch: "feat/demo",
            requestId: "11111111-2222-4333-8444-555555555555", parentId: branch.data.id,
        });
        expect(started.status).toBe(200);
        expect(started.data.cwd).toBe("C:/trees/child");
        expect(device.ops("start")[0].args.worktree).toEqual({ branch: "feat/demo", requestId: "11111111-2222-4333-8444-555555555555" });
        const tree = (await f.get("cli-agents")).data.workbench;
        expect(tree.find((s) => s.id === branch.data.id)?.sessionKey).toBe(keyOf(device, "child1"));
    });
});
describe("side chats", () => {
    it("binds a side row to a session the hub has not listed yet, so the first send stays in that row", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "side");
        const key = await sessionOn(f, device, "p1", "idle");
        const requestId = ids.request();
        const branch = await f.call("cli-agents/sessions/branch", { parentKey: key, requestId, title: "侧聊", kind: "side" });
        expect(branch.status).toBe(200);
        // a retry of the same branch is the same row
        expect((await f.call("cli-agents/sessions/branch", { parentKey: key, requestId, title: "侧聊", kind: "side" })).data.id).toBe(branch.data.id);
        // the device answers the start before it lists the new session
        device.onOp = (message) => message.op === "start"
            ? { ok: true, result: { ref: "claude:side1", terminal: "hc://side1", cwd: message.args.cwd } }
            : message.op === "send" ? { ok: true, result: { turn: 1, started: true } } : { ok: true, result: {} };
        const started = await f.call("cli-agents/start", { deviceId: device.id, engine: "claude", cwd: "C:/proj", parentId: branch.data.id });
        expect(started.status).toBe(200);
        const sideKey = keyOf(device, "side1");
        let tree = (await f.get("cli-agents")).data.workbench;
        expect(tree.find((s) => s.id === branch.data.id)).toMatchObject({ sessionKey: sideKey, kind: "side", parentId: tree.find((s) => s.sessionKey === key)?.id });
        device.sessions([runningWire("side1", { state: "idle" })]);
        await until(() => f.app.cliHub.list().sessions.some((s) => s.key === sideKey), "side session listed");
        const sent = await f.call("cli-agents/send", { key: sideKey, text: "引用「x」\n\n问题", delivery: "send", clientMessageId: ids.client(), requestId: ids.request() });
        expect(sent.status).toBe(200);
        tree = (await f.get("cli-agents")).data.workbench;
        // no second row appeared for the side session
        expect(tree.filter((s) => s.sessionKey === sideKey)).toHaveLength(1);
        expect(tree.find((s) => s.sessionKey === sideKey)?.kind).toBe("side");
    });
});
describe("notes", () => {
    it("creates, lists, edits and deletes notes, and keeps them encrypted at rest", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "notes");
        const key = await sessionOn(f, device, "n1", "idle");
        expect((await f.get("cli-agents/notes?key=" + encodeURIComponent(key))).data.notes).toEqual([]);
        // asking for notes does not create a logical row
        expect((await f.get("cli-agents")).data.workbench.find((s) => s.sessionKey === key)).toBeUndefined();
        const noteId = "note-" + ids.client();
        const context = { prefix: "存在并发", suffix: "的写入路径" };
        const created = await f.call("cli-agents/notes", { key, id: noteId, message: "m1", quote: "竞态条件", body: "这里要加锁", start: 4, end: 8, num: 1, context });
        expect(created.status).toBe(200);
        expect(created.data.note).toMatchObject({ id: noteId, sessionKey: key, message: "m1", quote: "竞态条件", body: "这里要加锁", start: 4, end: 8, num: 1, version: 1 });
        // the same id again is the same note, not a second one
        const again = await f.call("cli-agents/notes", { key, id: noteId, message: "m1", quote: "竞态条件", body: "这里要加锁", start: 4, end: 8, num: 1 });
        expect(again.data.note.id).toBe(noteId);
        const second = await f.call("cli-agents/notes", { key, message: "m2", quote: "另一段", body: "第二条" });
        expect(second.data.note).toMatchObject({ num: 2, start: null, end: null });
        const listed = (await f.get("cli-agents/notes?key=" + encodeURIComponent(key))).data.notes;
        expect(listed.map((n) => n.body)).toEqual(["这里要加锁", "第二条"]);
        // the quote and the text never sit in the table as plain text
        const stored = f.app.store.all("SELECT content FROM cli_agent_notes").map((row) => String(row.content)).join("");
        expect(stored).not.toContain("竞态条件");
        expect(stored).not.toContain("这里要加锁");
        expect(stored).not.toContain(context.prefix);
        expect(stored).not.toContain(context.suffix);
        expect(listed[0]?.context).toEqual(context);
        const edited = await f.call("cli-agents/notes/update", { id: noteId, expectedVersion: 1, body: "改成读写锁" });
        expect(edited.data.note).toMatchObject({ body: "改成读写锁", version: 2, quote: "竞态条件", context });
        const stale = await f.call("cli-agents/notes/update", { id: noteId, expectedVersion: 1, body: "旧版本的修改" });
        expect(stale.status).toBe(409);
        expect((await f.call("cli-agents/notes/delete", { id: noteId, expectedVersion: 1 })).status).toBe(409);
        expect((await f.call("cli-agents/notes/delete", { id: noteId, expectedVersion: 2 })).status).toBe(200);
        expect((await f.call("cli-agents/notes/delete", { id: noteId, expectedVersion: 2 })).status).toBe(404);
        expect((await f.call("cli-agents/notes/update", { id: noteId, expectedVersion: 2, body: "x" })).status).toBe(404);
        const left = (await f.get("cli-agents/notes?key=" + encodeURIComponent(key))).data.notes;
        expect(left.map((n) => n.body)).toEqual(["第二条"]);
    });
    it("scopes notes to their session, follows the logical session across a key change, and rejects bad input", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "scope");
        const a = await sessionOn(f, device, "a1", "idle");
        // a delta, not another full snapshot: that would drop the first session
        const b = keyOf(device, "b1");
        device.sessions([runningWire("b1", { state: "idle" })]);
        await until(() => f.app.cliHub.list().sessions.some((s) => s.key === b), "second session listed");
        const made = await f.call("cli-agents/notes", { key: a, id: "shared-id", message: "m", quote: "q", body: "a 的注释" });
        expect(made.status).toBe(200);
        expect((await f.get("cli-agents/notes?key=" + encodeURIComponent(b))).data.notes).toEqual([]);
        // an id that belongs to another session is not reusable there
        expect((await f.call("cli-agents/notes", { key: b, id: "shared-id", message: "m", quote: "q", body: "b" })).status).toBe(409);
        // rebinding the logical session to a new native key keeps its notes
        const row = (await f.get("cli-agents")).data.workbench.find((s) => s.sessionKey === a);
        device.sessions([runningWire("a2", { state: "idle" })]);
        await until(() => f.app.cliHub.list().sessions.some((s) => s.key === keyOf(device, "a2")), "resumed key listed");
        f.app.cliWorkbench.bind(row.id, keyOf(device, "a2"));
        expect((await f.get("cli-agents/notes?key=" + encodeURIComponent(keyOf(device, "a2")))).data.notes.map((n) => n.body)).toEqual(["a 的注释"]);
        expect((await f.get("cli-agents/notes?key=" + encodeURIComponent(row.id))).data.notes).toHaveLength(1);
        for (const bad of [
            { key: a, message: "", quote: "q", body: "x" },
            { key: a, message: "m", quote: "  ", body: "x" },
            { key: a, message: "m", quote: "q", body: "" },
            { key: a, message: "m", quote: "q", body: "x", start: 5, end: 5 },
            { key: a, message: "m", quote: "q", body: "x", start: 1 },
            { key: a, message: "m", quote: "q", body: "x", context: { prefix: 0, suffix: "" } },
            { key: a, message: "m", quote: "q", body: "x", context: { prefix: "", suffix: "s".repeat(33) } },
            { key: "not a key", message: "m", quote: "q", body: "x" },
        ])
            expect((await f.call("cli-agents/notes", bad)).status).toBe(400);
        expect((await f.call("cli-agents/notes", { key: a, message: "m", quote: "q", body: "x".repeat(4001) })).status).toBe(413);
        expect((await f.call("cli-agents/notes/update", { id: "shared-id", body: "x" })).status).toBe(400);
    });
    it("is for the owner only", async () => {
        const f = await fixture();
        const anon = await fetch(f.app.origin + "/api/cli-agents/notes?key=x");
        expect(anon.status).toBe(401);
        const member = await f.app.cliRoutes.handle({ method: "GET", pathname: "/api/cli-agents/notes", search: new URLSearchParams({ key: "d:claude:a" }), sessionId: "s", owner: false });
        expect(member?.status).toBe(403);
        const write = await f.app.cliRoutes.handle({ method: "POST", pathname: "/api/cli-agents/notes", search: new URLSearchParams(), sessionId: "s", owner: false, data: { key: "d:claude:a", message: "m", quote: "q", body: "b" } });
        expect(write?.status).toBe(403);
    });
    it("refuses non-human actors attempting to resume a paused queue while allowing the human owner", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "human-only-resume");
        const key = await sessionOn(f, device, "r1", "running");
        const queued = await f.call("cli-agents/send", { key, text: "排队消息", delivery: "queue", clientMessageId: "m-resume-1", requestId: ids.request() });
        expect(queued.status).toBe(200);
        await f.call("cli-agents/interrupt", { key, requestId: ids.request() });
        expect(f.app.cliWorkbench.queueForSessionKey(key)).toMatchObject({ paused: true, pauseReason: "stopped" });
        for (const actor of ["bot:b1", "team:run1:lead", "supervisor", "system", "bot-links", ""]) {
            expect(() => f.app.cliWorkbench.resume(actor, key)).toThrow("只有用户本人可以恢复暂停的队列");
        }
        expect(f.app.cliWorkbench.queueForSessionKey(key)).toMatchObject({ paused: true, pauseReason: "stopped" });
        device.sessions([runningWire("r1", { state: "idle" })]);
        await until(() => f.app.cliHub.session(key)?.state === "idle", "idle");
        const resumed = await f.call("cli-agents/queue/resume", { key });
        expect(resumed.status).toBe(200);
        expect(f.app.cliWorkbench.queueForSessionKey(key)?.paused).toBe(false);
        await until(() => device.ops("send").some((op) => op.args.text === "排队消息"), "queued message sent after human resume");
    });
    it("carries inherited effort across account handoff only when the device supports launchOptions", async () => {
        const runCase = async (withLaunchOptions) => {
            const f = await fixture();
            const features = withLaunchOptions ? [...CLI_FEATURES] : CLI_FEATURES.filter((feat) => feat !== "launchOptions");
            const device = await connectDevice(f, withLaunchOptions ? "handoff-effort-full" : "handoff-effort-legacy", features);
            device.send({
                type: "cli.accounts",
                accounts: [
                    { id: "default:claude", engine: "claude", name: "默认", builtIn: true, isDefault: true, sharedHome: false, continuationKey: "home-a", dirLabel: "", status: "ok" },
                    { id: "work:claude", engine: "claude", name: "工作", builtIn: false, isDefault: false, sharedHome: false, continuationKey: "home-b", dirLabel: "~/.claude-work", status: "ok" },
                ],
            });
            await until(() => f.app.cliHub.list().devices.find((d) => d.id === device.id)?.accounts?.length === 2, "accounts synced");
            const oldKey = keyOf(device, "h1");
            const newKey = keyOf(device, "h2");
            device.onOp = (message) => {
                if (message.op === "stop_session")
                    return { ok: true, result: { stopped: true } };
                if (message.op === "read")
                    return { ok: true, result: { items: [], more: false } };
                if (message.op === "start") {
                    device.sessions([runningWire("h2", { state: "idle", accountId: "work:claude" })]);
                    return { ok: true, result: { ref: "claude:h2", terminal: "hc://h2" } };
                }
                if (message.op === "send")
                    return { ok: true, result: { turn: 1, started: true } };
                return { ok: true, result: {} };
            };
            device.sessions([runningWire("h1", { state: "idle", model: "opus", effort: "xhigh", accountId: "default:claude" })], { full: true });
            await until(() => f.app.cliHub.session(oldKey)?.effort === "xhigh", "session listed with effort");
            const switched = await f.call("cli-agents/sessions/switch-account", { key: oldKey, accountId: "work:claude" });
            expect(switched.status).toBe(200);
            expect(switched.data.mode).toBe("handoff");
            const materialized = await f.call("cli-agents/sessions/materialize-handoff", { key: oldKey });
            expect(materialized.status).toBe(200);
            expect(materialized.data.key).toBe(newKey);
            const startArgs = device.ops("start").at(-1)?.args;
            // the previous session had no recorded mode
            expect(startArgs.permissions).toBe("full");
            if (withLaunchOptions) {
                expect(startArgs.effort).toBe("xhigh");
                expect(startArgs.model).toBe("opus");
            }
            else {
                expect(startArgs.effort).toBeUndefined();
                expect(startArgs.model).toBeUndefined();
            }
        };
        await runCase(true);
        await runCase(false);
    });
    it("withdraws pre-upgrade pending team:open outbox entries without affecting user messages (including nex-open request_id) or already-sent entries", async () => {
        const f = await fixture();
        const device = await connectDevice(f, "legacy-open-cleanup");
        const key = await sessionOn(f, device, "s-open", "idle");
        const wb = f.app.cliWorkbench.ensureSession(key);
        const wbId = String(wb.id);
        const at = Date.now();
        // Seed: (1) already-sent legacy team:open row, (2) pending legacy team:open row,
        // (3) pending real user message, (4) pending real user message whose request_id happens to start with `nex-open:`.
        f.app.store.insert("cli_agent_outbox", {
            id: "legacy-open-sent",
            workbench_id: wbId,
            session_key: key,
            seq: 1,
            delivery: "queue",
            status: "sent",
            client_message_id: "nex-open:sent-1",
            request_id: "nex-open:sent-1",
            body: f.app.store.encrypt(JSON.stringify({ text: "历史已发", actor: "team:open" })),
            op_id: "op-old-sent",
            revises_message_id: null,
            version: 1,
            created_at: at - 2000,
            updated_at: at - 2000,
        });
        f.app.store.insert("cli_agent_outbox", {
            id: "legacy-open-pending",
            workbench_id: wbId,
            session_key: key,
            seq: 2,
            delivery: "queue",
            status: "pending",
            client_message_id: "nex-open:pending-1",
            request_id: "nex-open:pending-1",
            body: f.app.store.encrypt(JSON.stringify({ text: "升级前未发的首条消息", actor: "team:open" })),
            op_id: null,
            revises_message_id: null,
            version: 1,
            created_at: at - 1000,
            updated_at: at - 1000,
        });
        f.app.store.insert("cli_agent_outbox", {
            id: "user-pending-after-open",
            workbench_id: wbId,
            session_key: key,
            seq: 3,
            delivery: "queue",
            status: "pending",
            client_message_id: "user-msg-1",
            request_id: "user-req-1",
            body: f.app.store.encrypt(JSON.stringify({ text: "用户的正常排队消息", actor: "owner-session" })),
            op_id: null,
            revises_message_id: null,
            version: 1,
            created_at: at,
            updated_at: at,
        });
        f.app.store.insert("cli_agent_outbox", {
            id: "user-crafted-nex-open-req",
            workbench_id: wbId,
            session_key: key,
            seq: 4,
            delivery: "queue",
            status: "pending",
            client_message_id: "nex-open:user-crafted",
            request_id: "nex-open:user-crafted",
            body: f.app.store.encrypt(JSON.stringify({ text: "用户自带nex-open前缀的消息", actor: "owner-session" })),
            op_id: null,
            revises_message_id: null,
            version: 1,
            created_at: at + 1,
            updated_at: at + 1,
        });
        f.app.store.run("INSERT OR REPLACE INTO cli_agent_queue_state(workbench_id,session_key,paused,pause_reason,next_seq,updated_at) VALUES(?,?,0,NULL,5,?)", wbId, key, at);
        // Pause automation & reboot workbench: legacy `team:open` pending entry is withdrawn on startup;
        // sent entry stays sent; BOTH real user messages (including the `nex-open:` request_id) stay pending.
        f.app.cliHub.setAutomationPaused("owner", true);
        f.app.cliWorkbench.close();
        const restarted = new CliAgentWorkbench(f.app.cliHub, f.app.store);
        cleanups.push(() => restarted.close());
        const rowStatus = (entryId) => f.app.store.get("SELECT status FROM cli_agent_outbox WHERE id=?", entryId)?.status;
        expect(rowStatus("legacy-open-sent")).toBe("sent");
        expect(rowStatus("legacy-open-pending")).toBe("withdrawn");
        expect(rowStatus("user-pending-after-open")).toBe("pending");
        expect(rowStatus("user-crafted-nex-open-req")).toBe("pending");
        // Also verify runtime pump guard withdraws a legacy `team:open` entry without sending it, then dispatches BOTH real user messages.
        f.app.store.insert("cli_agent_outbox", {
            id: "legacy-open-runtime",
            workbench_id: wbId,
            session_key: key,
            seq: 2,
            delivery: "queue",
            status: "pending",
            client_message_id: "legacy-open-rt",
            request_id: "other-req-rt",
            body: f.app.store.encrypt(JSON.stringify({ text: "运行时旧open消息", actor: "team:open" })),
            op_id: null,
            revises_message_id: null,
            version: 1,
            created_at: at,
            updated_at: at,
        });
        restarted.pump(wbId);
        await until(() => device.ops("send").some((op) => op.args.text === "用户的正常排队消息"), "first user message sent");
        expect(rowStatus("legacy-open-runtime")).toBe("withdrawn");
        // End turn so the second user message (with `nex-open:` request_id) also dispatches normally.
        device.turn("s-open", 1);
        await until(() => device.ops("send").some((op) => op.args.text === "用户自带nex-open前缀的消息"), "user nex-open prefixed message sent");
        expect(device.ops("send").map((op) => op.args.text)).toEqual(["用户的正常排队消息", "用户自带nex-open前缀的消息"]);
    });
});
