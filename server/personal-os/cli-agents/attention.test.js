// Agent area phase 2: attention phases, read tracking ("seen"), WebSocket
// attention snapshots, HTTP seen/draft routes, state.cliAgents.needsYou and
// input guard yielding Bot dispatches while the user is typing or just sent.
// Everything runs in a temp directory against a fake model and simulated
// devices; no real session, assistant or model is touched.
import { mkdtempSync, rmSync } from "node:fs";
import path from "node:path";
import os from "node:os";
import { randomBytes, randomUUID } from "node:crypto";
import { WebSocket } from "ws";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createPersonalApp } from "../index.ts";
import { ClientIdentity } from "../clients.ts";
import { CoreStore, hash } from "../store.ts";
import { startFakeModel } from "../../runtime/pi/p0/fake-model.ts";
import { parseServerMessage } from "../../../shared/cli-agents.ts";
import { BotLinks } from "./bot-links.ts";
import { notificationText } from "../notification-preview.ts";
import { activityState } from "../live-activity.ts";
import { WorkspacePush } from "../push.ts";
import { Vault } from "../vault.ts";
import { CliAgentHub } from "./hub.ts";
import { ATTENTION_GRACE_MS, TEAM_PROGRESS_GRACE_MS, CliAttention, CliInputGuard, DRAFT_TTL_MS, HUMAN_SEND_COOLDOWN_MS, INPUT_GUARD_TIMEOUT_MESSAGE, MOBILE_PENDING_MAX_DELAY_MS, isCliReplyQuestion, isHumanSendActor, } from "./attention.ts";
const cleanups = [];
afterEach(async () => {
    for (const cleanup of cleanups.splice(0).reverse())
        await cleanup();
});
const OWNER = "synthetic-attention-owner";
const CAP = { version: 1, engines: ["claude", "codex"], turnLedger: 1, terminal: { name: "herdr-core", version: "0.1.21", ready: true } };
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function until(read, what = "condition", ms = 15_000) {
    const end = Date.now() + ms;
    for (;;) {
        const value = read();
        if (value)
            return value;
        if (Date.now() > end)
            throw new Error("Timed out waiting for " + what);
        await wait(15);
    }
}
let seq = 0;
const wire = (nativeId, cwd, extra = {}) => ({
    engine: "claude",
    nativeId,
    configDir: "/cfg",
    cwd,
    title: "title " + nativeId,
    state: "idle",
    lastActivityAt: 1000 + (++seq),
    ...extra,
});
async function fixture(cliAgents = { graceMs: 0, attentionDebounceMs: 30 }, supervise = false) {
    const root = mkdtempSync(path.join(os.tmpdir(), "nex-cli-attention-"));
    cleanups.push(() => {
        if (path.dirname(root) !== os.tmpdir() || !path.basename(root).startsWith("nex-cli-attention-"))
            throw Error("Unsafe cleanup");
        rmSync(root, { recursive: true, force: true });
    });
    const fake = await startFakeModel();
    cleanups.push(() => fake.close());
    const app = await createPersonalApp({
        dir: root,
        key: randomBytes(32),
        token: OWNER,
        identity: false,
        memoryRuntime: false,
        hostDevice: false,
        cliAgents: { graceMs: 0, attentionDebounceMs: 30, ...cliAgents },
    });
    cleanups.push(() => app.close());
    clearInterval(app.runtime.memory.personal.timer);
    if (!supervise)
        app.cliSupervisor.close();
    app.store.saveConfig({ provider: "openai", endpoint: fake.origin + "/v1", model: "fake", apiKey: "synthetic-model-key" });
    const http = async (route, data, token = OWNER) => {
        const response = await fetch(app.origin + "/api/" + route, {
            method: data !== undefined ? "POST" : "GET",
            headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
            ...(data !== undefined ? { body: JSON.stringify(data) } : {}),
        });
        return { status: response.status, data: await response.json() };
    };
    const connect = async (name, sessions) => {
        const pair = (await http("devices", { name })).data;
        const ws = new WebSocket(app.origin.replace("http:", "ws:") + "/dcp/v1/connect", {
            headers: { Authorization: "Bearer " + pair.token },
        });
        cleanups.push(() => { ws.terminate(); });
        let itemNo = 0;
        const device = {
            id: String(pair.deviceId),
            ws,
            msgs: [],
            replies: {},
            send: (message) => ws.send(JSON.stringify(message)),
            sessions: (upserts, extra = {}) => device.send({ type: "cli.sessions", full: extra.full ?? false, upserts, removes: extra.removes ?? [], seq: ++seq }),
            ops: (op) => device.msgs.filter((m) => m.type === "cli.op" && (!op || m.op === op)),
            key: (nativeId) => `${pair.deviceId}:claude:${nativeId}`,
            turn: (nativeId, turn, reason = "end", endedAt = Date.now(), error) => device.send({ type: "cli.turn", ref: "claude:" + nativeId, turn, endedAt, reason, ...(error !== undefined ? { error } : {}) }),
            close: () => ws.terminate(),
        };
        ws.on("message", (raw, isBinary) => {
            if (isBinary)
                return;
            const message = JSON.parse(raw.toString());
            device.msgs.push(message);
            if (message.type !== "cli.op")
                return;
            const ref = String(message.args?.ref);
            const reply = device.replies[ref];
            const result = message.op === "read"
                ? { items: reply ? [{ kind: "assistant", id: "a" + (++itemNo), ts: Date.now(), text: reply }] : [], more: false }
                : message.op === "send"
                    ? { turn: 1, started: true }
                    : message.op === "interrupt"
                        ? { outcome: "ok" }
                        : {};
            device.send({ type: "cli.reply", opId: message.opId, ok: true, result });
        });
        const failed = new Promise((_, reject) => ws.on("error", reject));
        ws.on("open", () => ws.send(JSON.stringify({
            type: "hello", policyVersion: 1, read: true, exec: true, computer: false, platform: "macos",
            identity: { hostname: name, supported: ["device.info"] }, cliAgents: CAP,
        })));
        await Promise.race([until(() => device.msgs.find((m) => m.type === "bound"), "bound"), failed]);
        if (sessions.length) {
            device.sessions(sessions, { full: true });
            for (const session of sessions) {
                await until(() => app.cliHub.session(device.key(session.nativeId)), "session " + session.nativeId);
            }
        }
        return device;
    };
    const connectBrowser = async () => {
        const ws = new WebSocket(app.origin.replace("http:", "ws:") + "/api/cli-agents/stream", {
            headers: { Cookie: "nex=" + OWNER, Origin: app.origin },
        });
        cleanups.push(() => { ws.terminate(); });
        const browser = {
            ws,
            msgs: [],
            send: (message) => ws.send(JSON.stringify(message)),
            attentionMsgs: () => browser.msgs.filter((m) => m.type === "attention"),
        };
        ws.on("message", (raw, isBinary) => {
            if (!isBinary)
                browser.msgs.push(JSON.parse(raw.toString()));
        });
        await new Promise((resolve, reject) => {
            ws.on("open", () => resolve());
            ws.on("error", reject);
            ws.on("unexpected-response", (_r, res) => reject(new Error("refused " + res.statusCode)));
        });
        return browser;
    };
    const bot = (name) => {
        const botId = app.store.createBot(name);
        app.agents.ensure(botId);
        return botId;
    };
    const tool = (providerId, args) => ({
        kind: "openai-tool",
        calls: [{ id: providerId, name: "broker", args: JSON.stringify(args) }],
    });
    const say = (text) => ({ kind: "openai-text", text });
    const call = (providerId) => app.store.get("SELECT * FROM tool_calls WHERE provider_tool_call_id=?", providerId);
    const result = (providerId) => JSON.parse(String(call(providerId)?.result_json ?? "null"));
    const chat = async (botId, content, clientId) => {
        const { taskId } = app.agents.send(botId, content, clientId);
        await until(() => app.store.get("SELECT id FROM tasks WHERE id=? AND ended_at IS NOT NULL", taskId), "task " + clientId);
        return taskId;
    };
    return { app, fake, http, connect, connectBrowser, bot, tool, say, call, result, chat };
}
// Connect sockets first. Only fast-forward the synchronous Core events and
// their timers, leaving real I/O and fixture shutdown on the real clock.
function fakeTime(attention) {
    attention.flush();
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"] });
    cleanups.push(() => { vi.useRealTimers(); });
}
function finishTurn(hub, device, nativeId, turn, error) {
    hub.fromDevice(device.id, {
        type: "cli.turn", ref: "claude:" + nativeId, turn, reason: error ? "error" : "end",
        endedAt: turn * 1000, ...(error ? { error } : {}),
    });
    expect(hub.lastTurn(device.key(nativeId))?.turn).toBe(turn);
}
describe("migration 99", () => {
    it("creates cli_session_attention once, re-applies cleanly and enforces constraints", () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-attention-db-"));
        cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
        const key = randomBytes(32);
        let store = new CoreStore(dir, key, "synthetic");
        cleanups.push(() => store.close());
        const applied = () => store.all("SELECT version FROM schema_migrations WHERE version=99").length;
        expect(applied()).toBe(1);
        store.close();
        store = new CoreStore(dir, key, "synthetic");
        expect(applied()).toBe(1);
        store.run("DELETE FROM schema_migrations WHERE version=99");
        store.close();
        store = new CoreStore(dir, key, "synthetic");
        expect(applied()).toBe(1);
        store.insert("cli_session_attention", {
            session_key: "dev-1:claude:s1",
            ...store.scope(),
            phase: "done",
            phase_since: 1000,
            turn_ended_at: 1000,
            turn_device_ended_at: 999,
            turn_reason: "end",
            turn_error: null,
            turn_by_bot: 0,
            seen_at: 0,
        });
        expect(() => store.insert("cli_session_attention", {
            session_key: "dev-1:claude:bad-phase",
            ...store.scope(),
            phase: "unknown_phase",
            turn_by_bot: 0,
            seen_at: 0,
        })).toThrow();
        expect(() => store.insert("cli_session_attention", {
            session_key: "dev-1:claude:bad-reason",
            ...store.scope(),
            turn_reason: "timeout",
            turn_by_bot: 0,
            seen_at: 0,
        })).toThrow();
        expect(() => store.insert("cli_session_attention", {
            session_key: "dev-1:claude:bad-flag",
            ...store.scope(),
            turn_by_bot: 2,
            seen_at: 0,
        })).toThrow();
    });
});
describe("shared attention ServerMessage parser", () => {
    it("accepts valid attention snapshots and strips unknown fields (including a stale owner)", () => {
        const parsed = parseServerMessage({
            type: "attention",
            needsYou: 2,
            unread: 1,
            extra: "dropped",
            sessions: [
                {
                    key: "dev-1:claude:s1",
                    phase: "error",
                    rank: 0,
                    counted: true,
                    since: 12345,
                    error: "rate limit",
                    owner: { botId: "b1", name: "后端助手", origin: "project", ignored: 1 },
                    dispatch: {
                        id: "d1",
                        botId: "b1",
                        title: "修解析器",
                        status: "needs_user",
                        reworkCount: 1,
                        question: "要不要继续？",
                        doneWhen: ["单测通过"],
                        unknownField: true,
                    },
                },
                {
                    key: "dev-1:codex:s2",
                    phase: "done",
                    rank: 20,
                    counted: false,
                    since: 12346,
                },
            ],
        });
        expect(parsed).toEqual({
            type: "attention",
            needsYou: 2,
            unread: 1,
            sessions: [
                {
                    key: "dev-1:claude:s1",
                    phase: "error",
                    rank: 0,
                    counted: true,
                    since: 12345,
                    error: "rate limit",
                    dispatch: {
                        id: "d1",
                        botId: "b1",
                        title: "修解析器",
                        status: "needs_user",
                        reworkCount: 1,
                        question: "要不要继续？",
                        doneWhen: ["单测通过"],
                    },
                },
                {
                    key: "dev-1:codex:s2",
                    phase: "done",
                    rank: 20,
                    counted: false,
                    since: 12346,
                },
            ],
        });
    });
    it("rejects malformed attention snapshots and oversized values", () => {
        // error text only allowed on phase "error"
        expect(parseServerMessage({
            type: "attention",
            needsYou: 0,
            unread: 1,
            sessions: [{ key: "dev-1:claude:s1", phase: "done", rank: 20, counted: false, since: 1, error: "boom" }],
        })).toBeNull();
        // invalid phase
        expect(parseServerMessage({
            type: "attention",
            needsYou: 0,
            unread: 0,
            sessions: [{ key: "dev-1:claude:s1", phase: "bogus", rank: 0, counted: false, since: 1 }],
        })).toBeNull();
        // negative count
        expect(parseServerMessage({
            type: "attention",
            needsYou: -1,
            unread: 0,
            sessions: [],
        })).toBeNull();
        // oversized doneWhen array
        expect(parseServerMessage({
            type: "attention",
            needsYou: 0,
            unread: 0,
            sessions: [{
                    key: "dev-1:claude:s1",
                    phase: "dispatched",
                    rank: 31,
                    counted: false,
                    since: 1,
                    dispatch: {
                        id: "d1",
                        botId: "b1",
                        title: "t",
                        status: "running",
                        reworkCount: 0,
                        doneWhen: Array.from({ length: 21 }, () => "x"),
                    },
                }],
        })).toBeNull();
        // oversized error string
        expect(parseServerMessage({
            type: "attention",
            needsYou: 1,
            unread: 0,
            sessions: [{
                    key: "dev-1:claude:s1",
                    phase: "error",
                    rank: 0,
                    counted: true,
                    since: 1,
                    error: "e".repeat(1001),
                }],
        })).toBeNull();
    });
});
describe("isCliReplyQuestion", () => {
    it.each([
        "继续部署？  \n\n",
        "All set.\r\n \r\nReady to proceed?\r\n",
        "检查已完成。\n\n请你确认目标分支。",
        "要不要一起处理第二项。",
        "是否需要保留旧文件。",
        "需要你选哪一项。",
        "你希望用哪个方案。",
        "你想要精简版，可以吗。",
        "SHOULD I continue.",
        "Do you want the full report.",
        "Would you like a preview.",
        "Which option works best.",
        "Tell me which one to use.",
        "Let me know when you're ready.",
        "```sh\necho done\n```\n继续？",
        "请确认" + "🟢".repeat(397),
        "x".repeat(500) + "?",
    ])("recognizes a question in the last paragraph %#", text => {
        expect(isCliReplyQuestion(text)).toBe(true);
    });
    it.each([
        "",
        "   \r\n \n",
        "已经完成。",
        "Tests passed.",
        "你希望选哪个方案？\n\n已使用默认配置。\n",
        "Should I continue?\r\n \r\nThe job finished.",
        "See /search?q=test for results.",
        "请确认\n\n```ts\nconst label = '可以吗？';\n```",
        "Done.\n~~~text\nWould you like this?\n~~~",
        "```\nfirst line\n\n请确认\n```\n\n",
        "```sh\necho 'Should I proceed?'",
        "示例\n\n    请确认？",
        "let me know" + "x".repeat(400),
    ])("ignores statements, earlier paragraphs and code %#", text => {
        expect(isCliReplyQuestion(text)).toBe(false);
    });
});
describe("collaboration attention", () => {
    function team() {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-attention-team-"));
        cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
        const store = new CoreStore(dir, randomBytes(32), OWNER);
        cleanups.push(() => store.close());
        const hub = new CliAgentHub(store, { sendCli() { }, sendCliBinary() { } }, () => { });
        cleanups.push(() => hub.close());
        const vault = new Vault(store);
        hub.notificationText = (...args) => notificationText(vault, ...args);
        const links = new BotLinks(store, hub, { systemInput: () => null, mainConversation: () => "", publish() { }, changed() { } });
        cleanups.push(() => links.close());
        const attention = new CliAttention(store, hub, links, () => { }, { debounceMs: 10 });
        cleanups.push(() => attention.close());
        const lead = "main:claude:lead", worker = "other:claude:worker";
        for (const [device, name] of [["main", "lead"], ["other", "worker"]]) {
            hub.deviceOnline(device, { version: 1, engines: ["claude"], terminal: { name: "herdr-core", version: "1", ready: true } });
            hub.fromDevice(device, { type: "cli.sessions", full: true, seq: ++seq, removes: [],
                upserts: [wire(name, "/work", { state: name === "lead" ? "idle" : "running" })] });
        }
        fakeTime(attention);
        const times = { created_at: Date.now(), updated_at: Date.now() };
        store.insert("cli_team_runs", { id: "run", lead_key: lead, device_id: "main", title: "协作", cwd: "/work",
            status: "active", limits_json: "{}", ...times });
        store.insert("cli_team_workers", { id: "w", run_id: "run", name: "api", engine: "claude", device_id: "other",
            session_key: worker, cwd: "/work", permissions: "ask", status: "active", ...times });
        store.insert("cli_team_tasks", { id: "task", run_id: "run", worker_id: "w", title: "检查", spec: store.encrypt("检查"),
            status: "running", ...times });
        store.insert("cli_team_dispatches", { id: "dispatch", task_id: "task", worker_id: "w", status: "running", ...times });
        const view = () => attention.snapshot().sessions.find(v => v.key === lead);
        function finish(turn, text, actor = "team:run:lead", error = false) {
            store.insert("cli_agent_ops", { id: "op" + turn, device_id: "main", session_key: lead, op: "send",
                args_json: "{}", status: "succeeded", created_by: actor, created_at: Date.now() });
            hub.fromDevice("main", { type: "cli.items", ref: "claude:lead",
                items: [{ kind: "assistant", id: "msg" + turn, ts: turn * 1000 - 1, text, replyPhase: "final" }] });
            hub.fromDevice("main", { type: "cli.turn", ref: "claude:lead", turn, endedAt: turn * 1000,
                reason: error ? "error" : "end", ...(error ? { error: text } : {}) });
            vi.advanceTimersByTime(15);
        }
        return { store, lead, worker, attention, hub, view, finish, links, vault };
    }
    it("defers user and intermediate wakeups, then shows only the final reply even after nex done", () => {
        const { store, attention, view, finish } = team();
        const results = [];
        attention.onChange(s => { for (const v of s.sessions)
            if (v.phase === "done")
                results.push(v.mobilePreview); });
        finish(1, "派发检查", "owner");
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(view()).toMatchObject({ phase: "working", mobileTeam: { total: 1, done: 0 } });
        finish(2, "继续等其他报告");
        vi.advanceTimersByTime(TEAM_PROGRESS_GRACE_MS);
        expect(view()?.phase).toBe("working");
        store.run("UPDATE cli_team_runs SET status='finished',finished_at=?", Date.now());
        finish(3, "接口检查通过");
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(results).toEqual(["接口检查通过"]);
        expect(attention.counts()).toEqual({ unread: 1, needsYou: 0 });
        attention.flush();
        expect(results).toHaveLength(1);
    });
    it("sends only the lead reply after worker questions, failures and an automatic summary", async () => {
        const { store, lead, hub, attention, finish, vault } = team();
        const sent = [];
        const push = new WorkspacePush(store, { topic: "ios.test", send: async (request) => {
                sent.push(request.payload);
                return { status: 200 };
            } }, vault, async () => true);
        cleanups.push(() => push.close());
        const clients = new ClientIdentity(store);
        const client = clients.login(clients.invite("phone").code, "phone");
        push.register(client.sessionId, { platform: "ios", bundleId: "ios.test", environment: "sandbox",
            token: "ab".repeat(32), cliEnabled: true, replyBotIds: [] });
        push.observe(hub, attention);
        finish(1, "已派发", "owner");
        hub.fromDevice("other", { type: "cli.sessions", full: false, seq: ++seq, removes: [], upserts: [wire("worker", "/work")] });
        hub.fromDevice("other", { type: "cli.items", ref: "claude:worker",
            items: [{ kind: "assistant", id: "q", ts: 999, text: "请主会话检查？", replyPhase: "final" }] });
        hub.fromDevice("other", { type: "cli.turn", ref: "claude:worker", turn: 1, endedAt: 1000, reason: "end" });
        await vi.advanceTimersByTimeAsync(ATTENTION_GRACE_MS);
        hub.fromDevice("other", { type: "cli.turn", ref: "claude:worker", turn: 2, endedAt: 2000, reason: "error", error: "检查失败" });
        await vi.advanceTimersByTimeAsync(ATTENTION_GRACE_MS);
        expect(sent).toEqual([]);
        store.run("UPDATE cli_team_dispatches SET status='reported'");
        finish(2, "接口检查结果已汇总");
        await vi.advanceTimersByTimeAsync(ATTENTION_GRACE_MS);
        hub.notifyTeam({});
        await vi.advanceTimersByTimeAsync(100);
        expect(sent).toHaveLength(1);
        expect(JSON.parse(sent[0])).toMatchObject({ cliSessionKey: lead,
            aps: { alert: { body: "接口检查结果已汇总" }, "interruption-level": "active" } });
    });
    it("keeps a pre-restart deferred reply in the list without replaying an alert", () => {
        const { store, attention, hub, links, finish, lead } = team();
        finish(1, "已分配检查");
        attention.close();
        const restarted = new CliAttention(store, hub, links, () => { });
        cleanups.push(() => restarted.close());
        expect(restarted.snapshot().sessions.find(s => s.key === lead)?.phase).toBe("working");
        hub.deviceOffline("other");
        vi.advanceTimersByTime(TEAM_PROGRESS_GRACE_MS);
        expect(restarted.snapshot().sessions.find(s => s.key === lead)).toMatchObject({ phase: "done", mobileSilent: true });
    });
    it("does not promote a mismatched run, worker, or stale actor after finish", () => {
        const { store, view, finish } = team();
        store.run("UPDATE cli_team_runs SET status='finished',finished_at=?", Date.now() - 1);
        for (const [index, actor] of ["team:other:lead", "team:run:worker", "team:run:lead", "secret:req", "supervisor"].entries()) {
            finish(index + 1, "继续吗？", actor);
            vi.advanceTimersByTime(ATTENTION_GRACE_MS);
            expect(view()).toBeUndefined();
        }
    });
    it("surfaces lead questions and failures immediately except while supervised", () => {
        const { store, lead, view, finish } = team();
        finish(1, "现在发布吗？");
        expect(view()?.phase).toBe("asked");
        finish(2, "连接中断", "team:run:lead", true);
        expect(view()?.phase).toBe("error");
        store.insert("cli_agent_supervision_actions", { id: "retry", session_key: lead, ended_at: 3000, turn: 3,
            kind: "retry", attempt: 1, due_at: Date.now(), status: "pending", created_at: Date.now() });
        finish(3, "自动重试", "owner", true);
        expect(view()?.phase).toBe("working");
        store.run("UPDATE cli_team_runs SET status='finished',finished_at=?", Date.now());
        finish(4, "汇总失败", "team:run:lead", true);
        expect(view()?.phase).toBe("error");
    });
    it("releases an offline worker by timer and never delays an offline lead", () => {
        const { attention, hub, view, finish } = team();
        finish(1, "检查已派发");
        hub.deviceOffline("other");
        const phases = [];
        attention.onChange(s => phases.push(...s.sessions.map(v => v.phase)));
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(view()?.phase).toBe("working");
        vi.advanceTimersByTime(TEAM_PROGRESS_GRACE_MS - ATTENTION_GRACE_MS);
        expect(phases).toContain("done");
        expect(view()?.phase).toBe("done");
        hub.deviceOnline("other", { version: 1, engines: ["claude"], terminal: { name: "herdr-core", version: "1", ready: true } });
        hub.deviceOffline("main");
        expect(view()?.phase).toBe("done");
    });
    it("recomputes on pending or queued lead mail, held mail, ready tasks and pause", () => {
        const { store, hub, view, finish } = team();
        finish(1, "检查已派发", "owner");
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        store.run("UPDATE cli_team_dispatches SET status='reported'");
        store.insert("cli_team_mail", { id: "mail", run_id: "run", seq: 1, sender: "worker:w", recipient: "lead",
            type: "report", subject: "报告", body: "ok", status: "pending", created_at: Date.now() });
        hub.notifyTeam({});
        expect(view()?.mobileTeam).toEqual({ total: 1, done: 1 });
        store.run("UPDATE cli_team_mail SET hold_reason='pull'");
        hub.notifyTeam({});
        expect(view()?.phase).toBe("done");
        store.run("UPDATE cli_team_mail SET hold_reason=NULL");
        for (const status of ["queued", "held"]) {
            store.run("UPDATE cli_team_mail SET status=?", status);
            hub.notifyTeam({});
            expect(view()?.phase).toBe(status === "held" ? "done" : "working");
        }
        store.run("UPDATE cli_team_tasks SET status='ready',updated_at=?", Date.now());
        store.run("UPDATE cli_team_workers SET status='starting'");
        hub.notifyTeam({});
        expect(view()?.phase).toBe("working");
        store.run("UPDATE cli_team_runs SET status='paused'");
        hub.notifyTeam({});
        expect(view()?.phase).toBe("done");
    });
    it("keeps held cards silent and counts released approvals, questions and secrets only on the lead", () => {
        const { hub, worker, lead, attention, view, finish } = team();
        finish(1, "检查已派发");
        const release = hub.addRequestHider(card => card.id === "approval");
        const expiresAt = Date.now() + 60_000;
        hub.fromDevice("other", { type: "cli.request", ref: "claude:worker", id: "approval", kind: "permission",
            tool: "Bash", summary: "private command", expiresAt });
        expect(view()?.phase).toBe("working");
        release();
        hub.notifyRequestsChanged(worker);
        expect(view()?.phase).toBe("needs_you");
        hub.fromDevice("other", { type: "cli.request", ref: "claude:worker", id: "question", kind: "question",
            tool: "Ask", summary: "确认时间？", expiresAt });
        hub.secretRequestsProvider = key => key && key !== worker ? [] : [{ id: "secret", key: worker, kind: "secret-fill",
                tool: "secret", summary: "private", createdAt: Date.now(), expiresAt }];
        hub.notifyRequestsChanged(worker);
        expect(view()?.workerCards?.map(c => c.preview)).toEqual([
            "工人 api：需要执行终端命令，允许吗？", "工人 api：确认时间？", "工人 api：请填写密钥",
        ]);
        const snapshot = attention.snapshot();
        expect(snapshot.needsYou).toBe(1);
        expect(snapshot.sessions.find(v => v.key === worker)).toMatchObject({ phase: "needs_you", counted: false });
        expect(activityState(snapshot.sessions.filter(v => v.mobileTitle)).items.map(v => v.key)).toEqual([lead]);
        expect(parseServerMessage({ type: "attention", ...snapshot })).toMatchObject({ sessions: snapshot.sessions });
    });
});
describe("CliAttention grace and human routing", () => {
    it("publishes each surviving result once at its own Core deadline, with matching badge counts", async () => {
        const f = await fixture();
        const d = await f.connect("mac-grace", [wire("a", "/a"), wire("b", "/b")]);
        const { cliAttention: attention, cliHub: hub } = f.app;
        fakeTime(attention);
        const pushed = vi.fn();
        attention.onChange(pushed);
        const start = Date.now();
        expect(ATTENTION_GRACE_MS).toBe(20_000);
        finishTurn(hub, d, "a", 1);
        vi.advanceTimersByTime(5_000);
        finishTurn(hub, d, "b", 1, "boom");
        vi.advanceTimersByTime(14_999);
        expect(attention.snapshot()).toEqual({ sessions: [], needsYou: 0, unread: 0 });
        expect(pushed).not.toHaveBeenCalled();
        vi.advanceTimersByTime(1);
        expect(pushed).toHaveBeenCalledTimes(1);
        expect(pushed).toHaveBeenLastCalledWith(expect.objectContaining({
            sessions: [expect.objectContaining({ key: d.key("a"), phase: "done", since: start })],
            needsYou: 0, unread: 1,
        }));
        vi.advanceTimersByTime(5_000);
        expect(pushed).toHaveBeenCalledTimes(2);
        expect(attention.counts()).toEqual({ needsYou: 1, unread: 1 });
        expect(pushed).toHaveBeenLastCalledWith(attention.snapshot());
        expect(attention.snapshot().sessions[0]).toMatchObject({
            key: d.key("b"), phase: "error", error: "boom", counted: true, since: start + 5_000,
        });
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(pushed).toHaveBeenCalledTimes(2);
    });
    it("retires resumed and seen turns even if running and idle were coalesced, and resets the deadline per turn", async () => {
        const f = await fixture();
        const d = await f.connect("mac-resume", [wire("again", "/a"), wire("read", "/b"), wire("later", "/c")]);
        const { cliAttention: attention, cliHub: hub } = f.app;
        fakeTime(attention);
        const pushed = vi.fn();
        attention.onChange(pushed);
        finishTurn(hub, d, "again", 1, "transient");
        finishTurn(hub, d, "read", 1);
        finishTurn(hub, d, "later", 1);
        vi.advanceTimersByTime(10_000);
        for (const state of ["running", "idle"]) {
            hub.fromDevice(d.id, {
                type: "cli.sessions", full: false, upserts: [wire("again", "/a", { state })], removes: [], seq: ++seq,
            });
            expect(hub.session(d.key("again"))?.state).toBe(state);
        }
        attention.seen(d.key("read"));
        finishTurn(hub, d, "later", 2);
        vi.advanceTimersByTime(ATTENTION_GRACE_MS - 1);
        expect(pushed).not.toHaveBeenCalled();
        vi.advanceTimersByTime(1);
        expect(attention.snapshot()).toMatchObject({
            sessions: [{ key: d.key("later"), phase: "done" }], needsYou: 0, unread: 1,
        });
    });
    it("lets a foreground pane acknowledge a silent result but never treats a subscription alone as a read", async () => {
        const f = await fixture();
        const d = await f.connect("mac-seen-early", [wire("s", "/s")]);
        const { cliAttention: attention, cliHub: hub } = f.app;
        fakeTime(attention);
        const key = d.key("s");
        finishTurn(hub, d, "s", 1, "boom");
        vi.advanceTimersByTime(500);
        const off = hub.subscribe(key, () => { });
        const silent = { type: "attention", ...attention.snapshot() };
        expect(parseServerMessage(silent)).toMatchObject({
            sessions: [{ key, phase: "idle", pendingResult: true, counted: false }], needsYou: 0, unread: 0,
        });
        expect(silent.sessions[0].error).toBeUndefined();
        attention.seen(key);
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(attention.snapshot()).toEqual({ sessions: [], needsYou: 0, unread: 0 });
        finishTurn(hub, d, "s", 2);
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(attention.snapshot()).toMatchObject({ sessions: [{ key, phase: "done" }], unread: 1 });
        off();
    });
    it("keeps waiting, approval, dispatch decisions and late questions immediate during grace", async () => {
        const f = await fixture();
        const d = await f.connect("mac-blocked", ["wait", "approve", "decide", "ask"].map(id => wire(id, "/" + id)));
        const bot = f.bot("主控");
        const { cliAttention: attention, cliHub: hub, store } = f.app;
        fakeTime(attention);
        finishTurn(hub, d, "ask", 1);
        vi.advanceTimersByTime(500);
        expect(attention.snapshot().sessions).toEqual([]);
        hub.fromDevice(d.id, { type: "cli.items", ref: "claude:ask", items: [
                { kind: "assistant", id: "a1", ts: 990, text: "要继续吗？" },
            ] });
        hub.fromDevice(d.id, {
            type: "cli.sessions", full: false, upserts: [wire("wait", "/wait", { state: "waiting" })], removes: [], seq: ++seq,
        });
        hub.fromDevice(d.id, {
            type: "cli.request", ref: "claude:approve", id: "approval-1", kind: "permission",
            tool: "Bash", summary: "检查", expiresAt: Date.now() + 60_000,
        });
        store.insert("bot_cli_dispatches", {
            id: "decision-1", bot_id: bot, session_key: d.key("decide"), title: "选方案", status: "needs_user",
            question: "选哪一个？", sent_at: Date.now(), created_at: Date.now(), updated_at: Date.now(),
        });
        attention.notify();
        expect(attention.counts()).toEqual({ needsYou: 3, unread: 1 });
        expect(Object.fromEntries(attention.snapshot().sessions.map(view => [view.key, view.phase]))).toEqual({
            [d.key("wait")]: "needs_you", [d.key("approve")]: "needs_you", [d.key("decide")]: "decide", [d.key("ask")]: "asked",
        });
    });
    it("keeps ordinary worker results in the lead inbox and surfaces unhandled worker failures", async () => {
        const f = await fixture();
        const d = await f.connect("mac-team", [wire("lead", "/l"), wire("worker", "/w")]);
        const { cliAttention: attention, cliHub: hub, cliTeams, store } = f.app;
        const at = Date.now();
        store.insert("cli_team_runs", {
            id: "run", lead_key: d.key("lead"), device_id: d.id, title: "协作", cwd: "/l",
            status: "active", limits_json: "{}", created_at: at, updated_at: at,
        });
        store.insert("cli_team_workers", {
            id: "worker", run_id: "run", name: "claude-1", engine: "claude", device_id: d.id,
            session_key: d.key("worker"), cwd: "/w", permissions: "ask", status: "active", created_at: at, updated_at: at,
        });
        store.insert("cli_team_tasks", {
            id: "task", run_id: "run", worker_id: "worker", title: "检查", spec: store.encrypt("检查"),
            status: "running", created_at: at, updated_at: at,
        });
        store.insert("cli_team_dispatches", {
            id: "dispatch", task_id: "task", worker_id: "worker", status: "running", created_at: at, updated_at: at,
        });
        // Even a direct user follow-up does not move a worker's report to the human inbox.
        await hub.send("owner", d.key("worker"), "进度如何");
        const report = await cliTeams.handleCall(d.id, "claude:worker", "report", { outcome: "succeeded", body: "检查完成" });
        expect(report.ok).toBe(true);
        expect(store.get("SELECT sender, recipient, type FROM cli_team_mail WHERE id=?", String(report.data?.mailId)))
            .toMatchObject({ sender: "worker:worker", recipient: "lead", type: "report" });
        fakeTime(attention);
        finishTurn(hub, d, "worker", 1);
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(attention.snapshot().sessions.some(s => s.key === d.key("worker"))).toBe(false);
        expect(attention.counts()).toEqual({ needsYou: 0, unread: 0 });
        finishTurn(hub, d, "worker", 2, "worker failed");
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(attention.snapshot().sessions.find(s => s.key === d.key("worker"))).toMatchObject({ phase: "error", counted: true });
        hub.fromDevice(d.id, {
            type: "cli.sessions", full: false, upserts: [wire("lead", "/l", { state: "running" })], removes: [], seq: ++seq,
        });
        expect(attention.counts()).toEqual({ needsYou: 0, unread: 0 });
        expect(attention.snapshot().sessions.some(s => s.key === d.key("worker"))).toBe(false);
    });
    it("wakes the reviewing Bot exactly once without a human unread increment or inbox push", async () => {
        const f = await fixture();
        const d = await f.connect("mac-review", [wire("child", "/child")]);
        const { cliAttention: attention, cliHub: hub, botLinks, agents, runtime, store } = f.app;
        const botId = f.bot("验收方");
        const key = d.key("child");
        const wake = vi.spyOn(runtime, "notifyAcceptedInput").mockImplementation(() => { });
        const published = vi.fn();
        agents.onPublished = published;
        const unread = () => agents.contacts().find(bot => bot.id === botId)?.unread_count;
        fakeTime(attention);
        const task = await botLinks.send({ bot_id: botId, task_id: null }, key, { title: "检查", text: "做检查" }, async () => { });
        hub.fromDevice(d.id, { type: "cli.items", ref: "claude:child", items: [
                { kind: "user", id: "prompt", ts: 800, text: "做检查" },
                { kind: "assistant", id: "reply", ts: 900, text: "已完成。" },
            ] });
        finishTurn(hub, d, "child", 1);
        await vi.advanceTimersByTimeAsync(ATTENTION_GRACE_MS);
        botLinks.drain();
        expect(wake).toHaveBeenCalledTimes(1);
        expect(store.all("SELECT role,kind FROM agent_messages WHERE source_key LIKE ?", `cli-dispatch:${String(task.dispatchId)}:%`))
            .toEqual([{ role: "system", kind: "activity" }]);
        expect(attention.snapshot()).toMatchObject({ sessions: [{ key, phase: "reviewing" }], needsYou: 0, unread: 0 });
        expect(unread()).toBe(0);
        expect(published).not.toHaveBeenCalled();
        agents.publish(botId, "system", "activity", "需要决定", "cli-dispatch-question:test");
        await Promise.resolve();
        expect(unread()).toBe(1);
        expect(published).toHaveBeenCalledTimes(1);
    });
    it("ignores legacy Bot links when surfacing completions, failures and questions", async () => {
        const f = await fixture();
        const d = await f.connect("mac-child", [wire("child", "/child")]);
        const { cliAttention: attention, cliHub: hub, store } = f.app;
        store.insert("bot_cli_sessions", {
            ...store.scope(), bot_id: f.bot("协调方"), session_key: d.key("child"), origin: "started", created_at: Date.now(),
        });
        fakeTime(attention);
        finishTurn(hub, d, "child", 1);
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(attention.snapshot()).toMatchObject({ sessions: [{ phase: "done" }], unread: 1, needsYou: 0 });
        finishTurn(hub, d, "child", 2, "lost");
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(attention.snapshot()).toMatchObject({ sessions: [{ phase: "error" }], needsYou: 1 });
        hub.fromDevice(d.id, { type: "cli.items", ref: "claude:child", items: [
                { kind: "assistant", id: "q", ts: 2990, text: "继续吗？" },
            ] });
        finishTurn(hub, d, "child", 3);
        expect(attention.snapshot()).toMatchObject({ sessions: [{ phase: "asked" }], unread: 1 });
    });
    it("suppresses only the failed turn being retried and rechecks it when supervision is disabled", async () => {
        const f = await fixture({}, true);
        const d = await f.connect("mac-retry", [wire("retry", "/r")]);
        const { cliAttention: attention, cliHub: hub, cliSupervisor } = f.app;
        fakeTime(attention);
        finishTurn(hub, d, "retry", 1, "rate limit");
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(cliSupervisor.actions(1)[0]).toMatchObject({ status: "pending" });
        expect(attention.snapshot()).toEqual({ sessions: [], needsYou: 0, unread: 0 });
        cliSupervisor.put(undefined, { transientRetry: false });
        expect(attention.snapshot()).toMatchObject({ sessions: [{ phase: "error" }], needsYou: 1 });
    });
    it("keeps a wait with a scheduled wakeup quiet until the wakeup is cancelled", async () => {
        const f = await fixture({}, true);
        const d = await f.connect("mac-wakeup", [wire("s", "/s")]);
        const { cliAttention: attention, cliHub: hub, cliSupervisor } = f.app;
        fakeTime(attention);
        cliSupervisor.put(undefined, { wakeup: true });
        hub.fromDevice(d.id, { type: "cli.items", ref: "claude:s", items: [
                { kind: "assistant", id: "wait", ts: Date.now() - 1, text: "等待 5 分钟再检查。" },
            ] });
        hub.fromDevice(d.id, { type: "cli.turn", ref: "claude:s", turn: 1, reason: "end", endedAt: Date.now() });
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(cliSupervisor.actions(1)[0]).toMatchObject({ kind: "wakeup", status: "pending" });
        expect(attention.snapshot()).toEqual({ sessions: [], needsYou: 0, unread: 0 });
        cliSupervisor.put(undefined, { wakeup: false });
        expect(attention.snapshot()).toMatchObject({ sessions: [{ phase: "done" }], unread: 1 });
    });
});
describe("CliAttention phases, priority, rank, counted and since", () => {
    it("holds both results and questions through queue drain, except while paused", async () => {
        const f = await fixture();
        const { cliAttention: attention, cliHub: hub, cliWorkbench: workbench } = f.app;
        const device = await f.connect("mac-queue", [wire("s1", "/w/app")]);
        const key = device.key("s1");
        const queue = () => workbench.queueForSessionKey(key);
        const turn = (n) => hub.fromDevice(device.id, {
            type: "cli.turn", ref: "claude:s1", turn: n, reason: "end", endedAt: n * 1000,
        });
        const expectWorking = () => expect(attention.snapshot()).toMatchObject({
            sessions: [{ key, phase: "working", rank: 30, counted: false }], needsYou: 0, unread: 0,
        });
        // Keep the consumer waiting on another operation with an idle session row.
        const busy = vi.spyOn(hub, "busy").mockReturnValue(true);
        await workbench.submit("owner", key, {
            delivery: "queue", text: "继续", clientMessageId: "cm-1", requestId: "req-1",
        });
        turn(1);
        expect(queue()).toMatchObject({ paused: false, entries: [{ status: "pending" }] });
        expectWorking();
        hub.fromDevice(device.id, { type: "cli.items", ref: "claude:s1", items: [
                { kind: "assistant", id: "a1", ts: 990, text: "还有问题吗？" },
            ] });
        attention.flush();
        expectWorking();
        await workbench.stop("owner", key);
        expect(queue()).toMatchObject({ paused: true, pauseReason: "stopped" });
        expect(attention.snapshot()).toMatchObject({ sessions: [{ phase: "asked" }], unread: 1 });
        busy.mockRestore();
        workbench.resume("owner", key);
        expect(queue()?.entries[0].status).toBe("claimed");
        expectWorking();
        await until(() => queue()?.entries[0].status === "sent", "queue receipt");
        expectWorking(); // receipt started a turn, but discovery still says idle
        fakeTime(attention);
        turn(2);
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(attention.snapshot()).toMatchObject({ sessions: [{ key, phase: "done" }], unread: 1 });
        expect(device.ops("send")).toHaveLength(1);
        expect(device.ops("read")).toHaveLength(0);
    });
    it("does not suppress a result for a queue paused by device disconnect", async () => {
        const f = await fixture();
        const device = await f.connect("mac-queue-offline", [wire("s1", "/w/app")]);
        const key = device.key("s1");
        device.turn("s1", 1);
        await until(() => f.app.cliHub.lastTurn(key));
        device.close();
        await until(() => f.app.cliHub.session(key)?.online === false);
        await f.app.cliWorkbench.submit("owner", key, {
            delivery: "queue", text: "继续", clientMessageId: "cm-offline", requestId: "req-offline",
        });
        expect(f.app.cliWorkbench.queueForSessionKey(key)).toMatchObject({
            paused: true, pauseReason: "device_offline", entries: [{ status: "pending" }],
        });
        // The turn already armed a real timer before the device disconnected.
        vi.useFakeTimers({ toFake: ["Date"] });
        try {
            vi.advanceTimersByTime(ATTENTION_GRACE_MS);
            expect(f.app.cliAttention.snapshot()).toMatchObject({ sessions: [{ key, phase: "done" }], unread: 1 });
        }
        finally {
            vi.useRealTimers();
        }
    });
    it("refines an unseen turn from late cached items without crossing a prompt or turn boundary", async () => {
        const f = await fixture();
        const { cliHub: hub } = f.app;
        f.app.cliAttention.close();
        let clock = 10_000;
        const attention = new CliAttention(f.app.store, hub, f.app.botLinks, () => { }, { clock: () => clock });
        cleanups.push(() => attention.close());
        const device = await f.connect("mac-questions", [wire("s1", "/w/app")]);
        const key = device.key("s1");
        const send = (message) => hub.fromDevice(device.id, { ref: "claude:s1", ...message });
        send({ type: "cli.turn", turn: 1, reason: "end", endedAt: 1000 });
        clock += ATTENTION_GRACE_MS;
        const result = attention.snapshot().sessions[0];
        expect(result.phase).toBe("done");
        clock += 100;
        send({ type: "cli.items", items: [
                { kind: "assistant", id: "a1", ts: 970, text: "检查通过。" },
                { kind: "assistant", id: "a2", ts: 980, text: "Would you like a diff.", replyPhase: "final" },
                { kind: "assistant", id: "progress", ts: 990, text: "Working.", replyPhase: "commentary" },
                { kind: "assistant", id: "attachment", ts: 995, text: "file.txt", replyPhase: "artifact" },
            ] });
        expect(attention.snapshot()).toMatchObject({
            sessions: [{ key, phase: "asked", since: result.since, counted: false }], needsYou: 0, unread: 1,
        });
        attention.seen(key);
        expect(attention.snapshot()).toEqual({ sessions: [], needsYou: 0, unread: 0 });
        send({ type: "cli.items", items: [{ kind: "assistant", id: "a2", ts: 980, text: "继续？" }] });
        expect(attention.snapshot().unread).toBe(0);
        clock += 100;
        send({ type: "cli.items", items: [
                { kind: "assistant", id: "a3", ts: 1100, text: "哪个方案？" },
                { kind: "assistant", id: "a4", ts: 1200, text: "已完成。" },
                { kind: "assistant", id: "future", ts: 2100, text: "继续？" },
            ] });
        send({ type: "cli.turn", turn: 2, reason: "end", endedAt: 2000 });
        clock += ATTENTION_GRACE_MS;
        expect(attention.snapshot().sessions[0]?.phase).toBe("done");
        send({ type: "cli.items", items: [{ kind: "user", id: "u3", ts: 2200, text: "新任务" }] });
        send({ type: "cli.turn", turn: 3, reason: "end", endedAt: 3000 });
        clock += ATTENTION_GRACE_MS;
        expect(attention.snapshot().sessions[0]?.phase).toBe("done");
        expect(device.ops("read")).toHaveLength(0);
    });
    it("uses device time for late ledger replies in unwatched sessions and never revives an earlier question", async () => {
        const f = await fixture();
        const { cliAttention: attention, cliHub: hub } = f.app;
        const device = await f.connect("mac-ledger", [wire("s1", "/w/app")]);
        fakeTime(attention);
        const key = device.key("s1");
        const send = (message) => hub.fromDevice(device.id, { ref: "claude:s1", ...message });
        const digest = {
            turnId: "t1", startedAt: 900, endedAt: 1000, outcome: "end", prompt: "检查", reply: "请确认结果。",
            plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [],
        };
        send({ type: "cli.turn", turn: 1, reason: "end", endedAt: 1000 });
        expect(attention.snapshot().sessions).toEqual([]);
        send({ type: "cli.turns", deviceNow: 2010, turns: [digest] });
        expect(attention.snapshot()).toMatchObject({ sessions: [{ key, phase: "asked" }], needsYou: 0, unread: 1 });
        send({ type: "cli.turn", turn: 2, reason: "end", endedAt: 2000 });
        expect(attention.snapshot().sessions).toEqual([]);
        send({ type: "cli.turns", deviceNow: 2010, turns: [
                { ...digest, turnId: "t2", startedAt: 1100, endedAt: null, outcome: "open", reply: "Should I continue." },
            ] });
        expect(attention.snapshot().sessions[0]?.phase).toBe("asked");
        send({ type: "cli.items", items: [
                { kind: "assistant", id: "final2", ts: 1999, text: "All done.", replyPhase: "final" },
            ] });
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(attention.snapshot().sessions[0]).toMatchObject({ phase: "done", mobilePreview: "All done." });
        send({ type: "cli.turns", deviceNow: 2010, turns: [
                { ...digest, turnId: "t2", startedAt: 1100, endedAt: 2000, reply: "Which option works?" },
            ] });
        expect(attention.snapshot().sessions[0]).toMatchObject({ phase: "asked", mobilePreview: "Which option works?" });
        attention.seenAll();
        expect(attention.snapshot()).toEqual({ sessions: [], needsYou: 0, unread: 0 });
        expect(device.ops("read")).toHaveLength(0);
    });
    it("classifies every phase branch, enforces priority order, computes rank/counted and omits hidden/archived sessions", async () => {
        const f = await fixture();
        f.app.cliAttention.close();
        let clock = 10_000;
        const attention = new CliAttention(f.app.store, f.app.cliHub, f.app.botLinks, () => undefined, {
            debounceMs: 60_000,
            clock: () => clock,
        });
        cleanups.push(() => attention.close());
        const b1 = f.bot("前端助手");
        const d1 = await f.connect("mac-1", [
            wire("wait", "/w/wait", { state: "waiting" }),
            wire("req", "/w/req", { state: "idle" }),
            wire("secret", "/w/secret", { state: "idle" }),
            wire("decide", "/w/decide", { state: "idle" }),
            wire("err", "/w/err", { state: "idle" }),
            wire("disp", "/w/disp", { state: "running" }),
            wire("work", "/w/work", { state: "running" }),
            wire("rev", "/w/rev", { state: "idle" }),
            wire("asked", "/w/asked"),
            wire("done", "/w/done", { state: "idle" }),
            wire("plain-idle", "/w/plain", { state: "idle" }),
            wire("hidden-s", "/w/hidden", { state: "waiting" }),
            wire("archived-s", "/w/archived", { state: "waiting", archived: true }),
        ]);
        f.app.cliHub.hide(d1.key("hidden-s"), true);
        const insertDispatch = (sessionKey, id, status, extra = {}) => {
            f.app.store.insert("bot_cli_dispatches", {
                id,
                bot_id: b1,
                session_key: sessionKey,
                title: "任务-" + id,
                done_when_json: JSON.stringify(["标准一", "标准二"]),
                status,
                rework_count: 1,
                after_turn: 0,
                sent_at: clock,
                created_at: clock,
                updated_at: clock,
                ...extra,
            });
        };
        // Pending permission request on "req"
        d1.send({
            type: "cli.request",
            ref: "claude:req",
            id: "perm-1",
            kind: "permission",
            tool: "Bash",
            summary: "run test",
            expiresAt: Date.now() + 60_000,
        });
        await until(() => f.app.cliHub.requests(d1.key("req")).length === 1, "req stored");
        // Pending secret card on "secret" (via hub.secretRequestsProvider, matching hub.summary())
        const originalSecretProvider = f.app.cliHub.secretRequestsProvider;
        const secretCard = {
            id: "sec-1",
            key: d1.key("secret"),
            kind: "secret-fill",
            tool: "Secret",
            summary: "fill token",
            createdAt: clock,
            expiresAt: clock + 60_000,
        };
        f.app.cliHub.secretRequestsProvider = (key) => (key && key !== secretCard.key ? [] : [secretCard]);
        cleanups.push(() => { f.app.cliHub.secretRequestsProvider = originalSecretProvider; });
        // Dispatches: decide (needs_user), disp (running even while session state=running), rev (reviewing)
        insertDispatch(d1.key("decide"), "d-decide", "needs_user", { question: "是否发布？" });
        insertDispatch(d1.key("disp"), "d-disp", "running");
        insertDispatch(d1.key("rev"), "d-rev", "reviewing");
        // Turn ends: err (error), done (end), plus priority checks on decide/wait/rev
        clock = 11_000;
        d1.turn("err", 1, "error", 5001, "API overloaded");
        d1.send({ type: "cli.items", ref: "claude:asked", items: [
                { kind: "assistant", id: "question", ts: 5000, text: "继续？" },
            ] });
        d1.turn("asked", 1, "end", 5001);
        d1.turn("done", 1, "end", 5002);
        // Also give "decide" an error turn to confirm decide > error priority
        d1.turn("decide", 1, "error", 5003, "old err");
        // Give "wait" a needs_user dispatch to confirm needs_you > decide priority
        insertDispatch(d1.key("wait"), "d-wait", "needs_user", { question: "ignored by needs_you" });
        // Give "rev" a normal turn end (no running dispatch when turn ended -> turn_by_bot=0) to confirm reviewing > done
        d1.turn("rev", 1, "end", 5004);
        await until(() => f.app.cliHub.lastTurn(d1.key("rev"))?.turn === 1, "turns processed");
        clock = 12_000;
        attention.flush();
        expect(attention.counts()).toEqual({ needsYou: 4, unread: 1 });
        clock += ATTENTION_GRACE_MS;
        const snap = attention.snapshot();
        const byKey = new Map(snap.sessions.map((s) => [s.key, s]));
        // Hidden, archived and plain idle sessions are excluded
        expect(byKey.has(d1.key("hidden-s"))).toBe(false);
        expect(byKey.has(d1.key("archived-s"))).toBe(false);
        expect(byKey.has(d1.key("plain-idle"))).toBe(false);
        // Every phase, rank, counted and payload field
        expect(byKey.get(d1.key("err"))).toMatchObject({ phase: "error", rank: 0, counted: true, since: 11_000, error: "API overloaded" });
        expect(byKey.get(d1.key("wait"))).toMatchObject({ phase: "needs_you", rank: 10, counted: true, since: 12_000 });
        expect(byKey.get(d1.key("req"))).toMatchObject({ phase: "needs_you", rank: 10, counted: true, since: 12_000 });
        expect(byKey.get(d1.key("secret"))).toMatchObject({ phase: "needs_you", rank: 10, counted: true, since: 12_000 });
        expect(byKey.get(d1.key("decide"))).toMatchObject({
            phase: "decide",
            rank: 11,
            counted: true,
            since: 12_000,
            dispatch: {
                id: "d-decide",
                botId: b1,
                title: "任务-d-decide",
                status: "needs_user",
                reworkCount: 1,
                question: "是否发布？",
                doneWhen: ["标准一", "标准二"],
            },
        });
        expect(byKey.get(d1.key("decide"))?.error).toBeUndefined();
        expect(byKey.get(d1.key("asked"))).toMatchObject({ phase: "asked", rank: 15, counted: false, since: 11_000 });
        expect(byKey.get(d1.key("done"))).toMatchObject({ phase: "done", rank: 20, counted: false, since: 11_000 });
        expect(byKey.get(d1.key("work"))).toMatchObject({ phase: "working", rank: 30, counted: false, since: 12_000 });
        expect(byKey.get(d1.key("disp"))).toMatchObject({
            phase: "dispatched",
            rank: 31,
            counted: false,
            since: 12_000,
            dispatch: { id: "d-disp", botId: b1, status: "running", reworkCount: 1, doneWhen: ["标准一", "标准二"] },
        });
        expect(byKey.get(d1.key("rev"))).toMatchObject({
            phase: "reviewing",
            rank: 32,
            counted: false,
            since: 12_000,
            dispatch: { id: "d-rev", status: "reviewing" },
        });
        // err (1) + wait/req/secret (3) + decide (1) = 5 counted; asked and done are unread
        expect(snap.needsYou).toBe(5);
        expect(snap.unread).toBe(2);
        expect(snap.sessions.filter(s => s.rank >= 11 && s.rank <= 20).map(s => s.phase)).toEqual(["decide", "asked", "done"]);
        // Ordering by rank ascending: error (0) first, reviewing (32) last; no session carries an owner
        expect(snap.sessions[0].phase).toBe("error");
        expect(snap.sessions.at(-1)?.phase).toBe("reviewing");
        expect(snap.sessions.some((s) => "owner" in s)).toBe(false);
        // When "err" starts running again, working overrides unseen error (session is currently running)
        clock = 13_000 + ATTENTION_GRACE_MS;
        d1.sessions([wire("err", "/w/err", { state: "running" })]);
        await until(() => f.app.cliHub.session(d1.key("err"))?.state === "running", "err running");
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === d1.key("err"))).toMatchObject({
            phase: "working",
            rank: 30,
            counted: false,
            since: 13_000 + ATTENTION_GRACE_MS,
        });
        expect(attention.snapshot().sessions.find((s) => s.key === d1.key("err"))?.error).toBeUndefined();
        // When the computer goes offline, state="waiting" no longer qualifies for needs_you
        clock = 14_000 + ATTENTION_GRACE_MS;
        d1.close();
        await until(() => f.app.cliHub.session(d1.key("wait"))?.online === false, "device offline");
        attention.flush();
        // "wait" falls through to decide (it had a needs_user dispatch); "req" and "secret" fall to idle and disappear
        expect(attention.snapshot().sessions.find((s) => s.key === d1.key("wait"))?.phase).toBe("decide");
        expect(attention.snapshot().sessions.find((s) => s.key === d1.key("req"))).toBeUndefined();
        expect(attention.snapshot().sessions.find((s) => s.key === d1.key("secret"))).toBeUndefined();
    });
    it("updates `since` only when a session's phase actually changes", async () => {
        const f = await fixture();
        f.app.cliAttention.close();
        let clock = 20_000;
        const attention = new CliAttention(f.app.store, f.app.cliHub, f.app.botLinks, () => undefined, {
            debounceMs: 60_000,
            clock: () => clock,
        });
        cleanups.push(() => attention.close());
        const d1 = await f.connect("mac-since", [wire("s1", "/w/app", { state: "running" })]);
        const key = d1.key("s1");
        expect(attention.snapshot().sessions.find((s) => s.key === key)).toMatchObject({ phase: "working", since: 20_000 });
        // Advance clock and mutate unrelated session title -> phase stays "working", since must not change
        clock = 25_000;
        d1.sessions([wire("s1", "/w/app", { state: "running", title: "updated title" })]);
        await until(() => f.app.cliHub.session(key)?.title === "updated title", "title updated");
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === key)).toMatchObject({ phase: "working", since: 20_000 });
        // Transition to "done" -> since updates to 30_000
        clock = 30_000;
        d1.sessions([wire("s1", "/w/app", { state: "idle", title: "updated title" })]);
        d1.turn("s1", 1, "end", 9001);
        await until(() => f.app.cliHub.session(key)?.state === "idle" && f.app.cliHub.lastTurn(key)?.turn === 1, "idle + turn");
        clock += ATTENTION_GRACE_MS;
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === key)).toMatchObject({ phase: "done", since: 30_000 });
        // Another unrelated update while still "done" -> since stays 30_000
        clock = 35_000 + ATTENTION_GRACE_MS;
        d1.sessions([wire("s1", "/w/app", { state: "idle", title: "title 3" })]);
        await until(() => f.app.cliHub.session(key)?.title === "title 3", "title 3");
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === key)).toMatchObject({ phase: "done", since: 30_000 });
    });
});
describe("seen, seenAll, turn replay suppression and Bot-dispatched turns", () => {
    it("clears done and error on seen/seenAll, ignores replayed endedAt, and excludes Bot-dispatched turns from unread", async () => {
        const f = await fixture();
        f.app.cliAttention.close();
        let clock = 50_000;
        let attention = new CliAttention(f.app.store, f.app.cliHub, f.app.botLinks, () => undefined, {
            debounceMs: 60_000,
            clock: () => clock,
        });
        cleanups.push(() => attention.close());
        const b1 = f.bot("开发助手");
        const d1 = await f.connect("mac-seen", [
            wire("s-done", "/w/1"),
            wire("s-err", "/w/2"),
            wire("s-bot", "/w/3"),
        ]);
        // Human turns end on s-done and s-err
        clock = 51_000;
        d1.turn("s-done", 1, "end", 8001);
        d1.turn("s-err", 1, "error", 8002, "boom");
        await until(() => f.app.cliHub.lastTurn(d1.key("s-err"))?.turn === 1, "turns recorded");
        clock += ATTENTION_GRACE_MS;
        attention.flush();
        expect(attention.snapshot()).toMatchObject({ needsYou: 1, unread: 1 });
        // seen(s-done) clears done
        clock += 1_000;
        attention.seen(d1.key("s-done"));
        expect(attention.snapshot().sessions.find((s) => s.key === d1.key("s-done"))).toBeUndefined();
        expect(attention.snapshot()).toMatchObject({ needsYou: 1, unread: 0 });
        // Replaying the same endedAt (e.g. after Core restart where hub.lastTurns is empty) must NOT make it unread again
        clock += 1_000;
        attention.close();
        attention = new CliAttention(f.app.store, f.app.cliHub, f.app.botLinks, () => undefined, {
            debounceMs: 60_000,
            clock: () => clock,
        });
        // Different turn number with the exact same device endedAt bypasses hub's in-memory dedup to exercise DB endedAt dedup
        d1.turn("s-done", 2, "end", 8001);
        await until(() => f.app.cliHub.lastTurn(d1.key("s-done"))?.turn === 2, "replayed turn");
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === d1.key("s-done"))).toBeUndefined();
        // A genuinely new turn with a new endedAt becomes unread again
        clock += 1_000;
        d1.turn("s-done", 3, "end", 8099);
        await until(() => f.app.cliHub.lastTurn(d1.key("s-done"))?.turn === 3, "new turn");
        clock += ATTENTION_GRACE_MS;
        attention.flush();
        expect(attention.snapshot()).toMatchObject({ needsYou: 1, unread: 1 });
        // seenAll clears both done and error
        clock += 1_000;
        attention.seenAll();
        expect(attention.snapshot()).toEqual({ sessions: [], needsYou: 0, unread: 0 });
        // Bot-dispatched turn: while a running dispatch exists, the turn end is tagged turn_by_bot=1
        clock += 1_000;
        f.app.store.insert("bot_cli_dispatches", {
            id: "d-bot-1",
            bot_id: b1,
            session_key: d1.key("s-bot"),
            title: "自动任务",
            done_when_json: "[]",
            status: "running",
            rework_count: 0,
            after_turn: 0,
            sent_at: clock,
            created_at: clock,
            updated_at: clock,
        });
        d1.turn("s-bot", 1, "error", 9001, "bot turn failed");
        await until(() => f.app.cliHub.lastTurn(d1.key("s-bot"))?.turn === 1, "bot turn ended");
        // Accept/close the dispatch directly and check it does NOT become unread done or error
        f.app.store.run("UPDATE bot_cli_dispatches SET status='accepted',updated_at=? WHERE id='d-bot-1'", clock);
        clock += ATTENTION_GRACE_MS;
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === d1.key("s-bot"))).toBeUndefined();
        expect(attention.snapshot()).toEqual({ sessions: [], needsYou: 0, unread: 0 });
    });
});
describe("WebSocket push, HTTP seen/draft routes and state.cliAgents.needsYou", () => {
    it("pushes initial attention snapshot on sub.list, pushes on change, and stays quiet when content is unchanged", async () => {
        const f = await fixture({ graceMs: 0, attentionDebounceMs: 30 });
        const d1 = await f.connect("mac-ws", [wire("s1", "/w/app", { state: "idle" })]);
        const key = d1.key("s1");
        const browser = await f.connectBrowser();
        browser.send({ type: "sub.list" });
        const initial = await until(() => browser.attentionMsgs()[0], "initial attention");
        expect(parseServerMessage(initial)).toEqual({ type: "attention", sessions: [], needsYou: 0, unread: 0 });
        // Unrelated title change on plain idle session produces the same empty snapshot -> no push
        d1.sessions([wire("s1", "/w/app", { state: "idle", title: "renamed" })]);
        await until(() => f.app.cliHub.session(key)?.title === "renamed", "renamed");
        await wait(120);
        expect(browser.attentionMsgs()).toHaveLength(1);
        // A quiet session still pushes when the grace timer expires.
        fakeTime(f.app.cliAttention);
        finishTurn(f.app.cliHub, d1, "s1", 1);
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        vi.useRealTimers();
        const afterTurn = await until(() => browser.attentionMsgs()[1], "attention push after turn");
        expect(parseServerMessage(afterTurn)).toMatchObject({
            type: "attention",
            needsYou: 0,
            unread: 1,
            sessions: [{ key, phase: "done", rank: 20, counted: false }],
        });
        // POST /api/cli-agents/seen clears unread and pushes immediately
        const res = await f.http("cli-agents/seen", { key });
        expect(res).toEqual({ status: 200, data: { ok: true } });
        const afterSeen = await until(() => browser.attentionMsgs()[2], "attention push after seen");
        expect(afterSeen).toEqual({ type: "attention", sessions: [], needsYou: 0, unread: 0 });
        // Calling seen again changes nothing -> no extra push
        expect(await f.http("cli-agents/seen", { key })).toEqual({ status: 200, data: { ok: true } });
        await wait(100);
        expect(browser.attentionMsgs()).toHaveLength(3);
    });
    it("enforces owner auth (403), validates params (400), and reflects needsYou in GET /api/state", async () => {
        const f = await fixture({ graceMs: 0, attentionDebounceMs: 20 });
        const d1 = await f.connect("mac-http", [
            wire("s1", "/w/1", { state: "waiting" }),
            wire("s2", "/w/2", { state: "idle" }),
        ]);
        const k1 = d1.key("s1");
        const k2 = d1.key("s2");
        // State reflects needsYou = 1 (s1 waiting)
        let state = await f.http("state");
        expect(state.status).toBe(200);
        expect(state.data.cliAgents).toMatchObject({ waiting: 1, running: 0, needsYou: 1 });
        // Error turn on s2 bumps needsYou to 2 (waiting + error) only after grace.
        fakeTime(f.app.cliAttention);
        finishTurn(f.app.cliHub, d1, "s2", 1, "syntax error");
        expect(f.app.cliAttention.counts().needsYou).toBe(1);
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        vi.useRealTimers();
        state = await f.http("state");
        expect(state.data.cliAgents).toMatchObject({ waiting: 1, running: 0, needsYou: 2 });
        // Seen clears s2 error -> needsYou back to 1
        expect(await f.http("cli-agents/seen", { key: k2 })).toEqual({ status: 200, data: { ok: true } });
        state = await f.http("state");
        expect(state.data.cliAgents).toMatchObject({ waiting: 1, running: 0, needsYou: 1 });
        // Seen all + draft valid calls return 200
        expect(await f.http("cli-agents/seen", { all: true })).toEqual({ status: 200, data: { ok: true } });
        expect(await f.http("cli-agents/draft", { key: k1, active: true })).toEqual({ status: 200, data: { ok: true } });
        expect(f.app.cliInputGuard.blocked(k1)).toBe(true);
        expect(await f.http("cli-agents/draft", { key: k1, active: false })).toEqual({ status: 200, data: { ok: true } });
        expect(f.app.cliInputGuard.blocked(k1)).toBe(false);
        // Invalid params -> 400
        expect((await f.http("cli-agents/seen", {})).status).toBe(400);
        expect((await f.http("cli-agents/seen", { all: false })).status).toBe(400);
        expect((await f.http("cli-agents/seen", { key: "bad-key" })).status).toBe(400);
        expect((await f.http("cli-agents/seen", { key: k1, all: true })).status).toBe(400);
        expect((await f.http("cli-agents/draft", {})).status).toBe(400);
        expect((await f.http("cli-agents/draft", { key: "bad-key", active: true })).status).toBe(400);
        expect((await f.http("cli-agents/draft", { key: k1, active: "yes" })).status).toBe(400);
        // Non-owner -> 403
        const other = randomUUID();
        f.app.store.insert("users", { id: other, display_name: "合成成员", status: "active", created_at: Date.now() });
        f.app.store.insert("memberships", { workspace_id: f.app.store.workspace, user_id: other, status: "active", created_at: Date.now() });
        const memberToken = "synthetic-attention-member";
        f.app.store.insert("user_sessions", {
            id: randomUUID(),
            workspace_id: f.app.store.workspace,
            user_id: other,
            token_hash: hash(memberToken),
            protocol: "local",
            revocation_mode: "local",
            created_at: Date.now(),
            expires_at: Date.now() + 60_000,
        });
        const memberSession = f.app.store.get("SELECT * FROM user_sessions WHERE token_hash=?", hash(memberToken));
        const originalAuth = ClientIdentity.prototype.authenticate;
        const spy = vi.spyOn(ClientIdentity.prototype, "authenticate").mockImplementation(function (token) {
            if (token === memberToken)
                return memberSession;
            return originalAuth.call(this, token);
        });
        try {
            expect((await f.http("cli-agents/seen", { key: k1 }, memberToken)).status).toBe(403);
            expect((await f.http("cli-agents/seen", { all: true }, memberToken)).status).toBe(403);
            expect((await f.http("cli-agents/draft", { key: k1, active: true }, memberToken)).status).toBe(403);
        }
        finally {
            spy.mockRestore();
        }
    });
});
describe("CliInputGuard unit behavior", () => {
    it("classifies human vs automated actors accurately", () => {
        expect(isHumanSendActor("sess-user-1")).toBe(true);
        expect(isHumanSendActor("workbench")).toBe(true);
        expect(isHumanSendActor("bot:b1")).toBe(false);
        expect(isHumanSendActor("supervisor")).toBe(false);
        expect(isHumanSendActor("team:run1:lead")).toBe(false);
        expect(isHumanSendActor("team:run1:worker")).toBe(false);
        expect(isHumanSendActor("team")).toBe(false);
        expect(isHumanSendActor("secret:req-1")).toBe(false);
        expect(isHumanSendActor("system")).toBe(false);
        expect(isHumanSendActor("bot-links")).toBe(false);
        expect(isHumanSendActor("")).toBe(false);
    });
    it("blocks for 20s on active draft, 30s on human/workbench send, ignores bot sends, and waits or times out", async () => {
        let clock = 100_000;
        const sleeps = [];
        const guard = new CliInputGuard({
            clock: () => clock,
            sleep: async (ms) => {
                sleeps.push(ms);
                clock += ms;
            },
        });
        const key = "dev-1:claude:s1";
        // Draft TTL = 20s, false clears immediately
        guard.draft(key, true);
        expect(guard.blocked(key)).toBe(true);
        clock += DRAFT_TTL_MS - 1;
        expect(guard.blocked(key)).toBe(true);
        clock += 1;
        expect(guard.blocked(key)).toBe(false);
        guard.draft(key, true);
        expect(guard.blocked(key)).toBe(true);
        guard.draft(key, false);
        expect(guard.blocked(key)).toBe(false);
        // Human send cooldown = 30s (and workbench counts as human)
        guard.observeSend("owner-session-id", key);
        expect(guard.blocked(key)).toBe(true);
        clock += HUMAN_SEND_COOLDOWN_MS - 1;
        expect(guard.blocked(key)).toBe(true);
        clock += 1;
        expect(guard.blocked(key)).toBe(false);
        guard.observeSend("workbench", key);
        expect(guard.blocked(key)).toBe(true);
        clock += HUMAN_SEND_COOLDOWN_MS;
        expect(guard.blocked(key)).toBe(false);
        // Bot and automated senders never block
        guard.observeSend("bot:assistant-1", key);
        guard.observeSend("supervisor", key);
        guard.observeSend("team:run-9:lead", key);
        guard.observeSend("secret:req-2", key);
        expect(guard.blocked(key)).toBe(false);
        // wait() polls by stepMs and resolves once draft expires
        sleeps.length = 0;
        guard.draft(key, true);
        await guard.wait(key, { maxMs: 90_000, stepMs: 5_000 });
        expect(sleeps).toEqual([5_000, 5_000, 5_000, 5_000]);
        expect(guard.blocked(key)).toBe(false);
        // wait() throws exact message when still blocked after maxMs
        sleeps.length = 0;
        guard.observeSend("owner-session-id", key);
        await expect(guard.wait(key, { maxMs: 2_500, stepMs: 1_000 })).rejects.toThrow(INPUT_GUARD_TIMEOUT_MESSAGE);
        expect(sleeps).toEqual([1_000, 1_000, 500]);
    });
});
describe("Bot dispatch input guard integration", () => {
    it("waits while a draft is active and proceeds as soon as the draft clears", async () => {
        const f = await fixture({
            graceMs: 0,
            inputGuard: { draftTtlMs: 20_000, sendCooldownMs: 30_000, defaultMaxMs: 5_000, defaultStepMs: 20 },
        });
        const d1 = await f.connect("mac-guard-draft", [wire("s1", "/w/app")]);
        const key = d1.key("s1");
        const b1 = f.bot("开发助手");
        // User starts typing a draft
        expect(await f.http("cli-agents/draft", { key, active: true })).toEqual({ status: 200, data: { ok: true } });
        f.fake.scripts.push(f.tool("send-1", { action: "cli.send", key, text: "请修一下测试", title: "修测试" }), f.say("已派活"));
        const taskPromise = f.chat(b1, "去派个活", "draft-wait-1");
        // While draft is active, no cli.op send reaches the device
        await wait(120);
        expect(d1.ops("send")).toHaveLength(0);
        // The dispatch is opened only after the wait, so a turn the user finishes meanwhile is not its base.
        expect(f.app.store.all("SELECT id FROM bot_cli_dispatches WHERE session_key=?", key)).toHaveLength(0);
        // Clear draft -> Bot proceeds and sends
        expect(await f.http("cli-agents/draft", { key, active: false })).toEqual({ status: 200, data: { ok: true } });
        await taskPromise;
        expect(d1.ops("send")).toHaveLength(1);
        expect(f.result("send-1")).toMatchObject({ sent: true, key });
        expect(f.app.store.all("SELECT id FROM bot_cli_dispatches WHERE session_key=? AND status='running'", key)).toHaveLength(1);
    }, 60_000);
    it("waits after a human send and does not block on a Bot's own send", async () => {
        const f = await fixture({
            graceMs: 0,
            inputGuard: { draftTtlMs: 20_000, sendCooldownMs: 200, defaultMaxMs: 5_000, defaultStepMs: 20 },
        });
        const d1 = await f.connect("mac-guard-human", [wire("s1", "/w/app")]);
        const key = d1.key("s1");
        const b1 = f.bot("开发助手");
        // Human sends via HTTP -> triggers hub onSendObserver
        const humanSent = await f.http("cli-agents/send", { key, text: "我先改一句" });
        expect(humanSent.status).toBe(200);
        expect(f.app.cliInputGuard.blocked(key)).toBe(true);
        // Bot attempts to send right away: waits for the human cooldown, then succeeds
        const startedAt = Date.now();
        f.fake.scripts.push(f.tool("bot-send-1", { action: "cli.send", key, text: "补充说明", title: "跟进" }), f.say("已发送"));
        await f.chat(b1, "发消息", "human-cooldown-1");
        expect(Date.now() - startedAt).toBeGreaterThanOrEqual(150);
        expect(f.result("bot-send-1")).toMatchObject({ sent: true, key });
        // Bot's own send must NOT mark the session as blocked
        expect(f.app.cliInputGuard.blocked(key)).toBe(false);
        const secondStart = Date.now();
        f.fake.scripts.push(f.tool("bot-send-2", { action: "cli.send", key, text: "第二条补充" }), f.say("第二条已发"));
        await f.chat(b1, "再发一条", "bot-own-send-2");
        expect(f.result("bot-send-2")).toMatchObject({ sent: true, key });
        // Ensure it did not sit through a wait timeout (worker spawn on Windows can take ~1.7s)
        expect(Date.now() - secondStart).toBeLessThan(4000);
    }, 60_000);
    it("rolls back new dispatch, follow-up and rework on wait timeout and returns the exact message to the model", async () => {
        const f = await fixture({
            graceMs: 0,
            inputGuard: { draftTtlMs: 20_000, sendCooldownMs: 30_000, defaultMaxMs: 60, defaultStepMs: 15 },
        });
        const d1 = await f.connect("mac-guard-timeout", [wire("s1", "/w/app")]);
        const key = d1.key("s1");
        const b1 = f.bot("开发助手");
        // Keep user draft active so every Bot send times out
        await f.http("cli-agents/draft", { key, active: true });
        // 1) New titled dispatch -> dispatch deleted, and no session link is ever written
        f.fake.scripts.push(f.tool("new-dispatch", { action: "cli.send", key, text: "开单", title: "新任务" }), f.say("稍后再试"));
        await f.chat(b1, "开新派活", "timeout-new-1");
        expect(f.result("new-dispatch")).toEqual({ error: INPUT_GUARD_TIMEOUT_MESSAGE });
        expect(f.app.store.all("SELECT id FROM bot_cli_dispatches WHERE session_key=?", key)).toHaveLength(0);
        expect(f.app.store.get("SELECT * FROM bot_cli_sessions WHERE session_key=?", key)).toBeUndefined();
        expect(d1.ops("send")).toHaveLength(0);
        // 2) Follow-up on an existing needs_user dispatch -> restored to needs_user with original question
        f.app.store.insert("bot_cli_dispatches", {
            id: "d-needs",
            bot_id: b1,
            session_key: key,
            title: "等决定",
            done_when_json: "[]",
            status: "needs_user",
            rework_count: 0,
            after_turn: 2,
            sent_at: 1000,
            question: "要保留旧字段吗？",
            created_at: 1000,
            updated_at: 1000,
        });
        f.fake.scripts.push(f.tool("followup-send", { action: "cli.send", key, text: "保留旧字段继续" }), f.say("用户还在输入"));
        await f.chat(b1, "用户答复了", "timeout-followup-2");
        expect(f.result("followup-send")).toEqual({ error: INPUT_GUARD_TIMEOUT_MESSAGE });
        expect(f.app.store.get("SELECT status,question,after_turn,sent_at FROM bot_cli_dispatches WHERE id='d-needs'")).toEqual({
            status: "needs_user",
            question: "要保留旧字段吗？",
            after_turn: 2,
            sent_at: 1000,
        });
        // 3) cli.review(rework) timeout -> restored to reviewing with original rework_count
        f.app.store.run("UPDATE bot_cli_dispatches SET status='reviewing',rework_count=1,question=NULL WHERE id='d-needs'");
        f.fake.scripts.push(f.tool("rework-call", { action: "cli.review", key, verdict: "rework", text: "补上单测" }), f.say("等用户输入完再返工"));
        await f.chat(b1, "验收返工", "timeout-rework-3");
        expect(f.result("rework-call")).toEqual({ error: INPUT_GUARD_TIMEOUT_MESSAGE });
        expect(f.app.store.get("SELECT status,rework_count,after_turn,sent_at FROM bot_cli_dispatches WHERE id='d-needs'")).toEqual({
            status: "reviewing",
            rework_count: 1,
            after_turn: 2,
            sent_at: 1000,
        });
        expect(d1.ops("send")).toHaveLength(0);
    }, 60_000);
});
describe("review fixes (#4, #5, #7, #14)", () => {
    it("resolves needs_user on human send and never lets decide hide a running session (#4)", async () => {
        const f = await fixture({ graceMs: 0 });
        const d1 = await f.connect("mac-decide", [wire("s1", "/w/app", { state: "idle" })]);
        const k1 = d1.key("s1");
        const b1 = f.bot("后端助手");
        const clock = 50_000;
        const attention = new CliAttention(f.app.store, f.app.cliHub, f.app.botLinks, () => { }, { clock: () => clock });
        cleanups.push(() => attention.close());
        f.app.store.insert("bot_cli_dispatches", {
            id: "d-decide-1", bot_id: b1, session_key: k1, title: "定方案", done_when_json: "[]",
            status: "needs_user", rework_count: 0, after_turn: 1, sent_at: 40_000, question: "选 A 还是 B？",
            created_at: 40_000, updated_at: 40_000,
        });
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === k1)?.phase).toBe("decide");
        expect(attention.snapshot().needsYou).toBe(1);
        // While the session is running, working takes precedence over decide.
        d1.sessions([wire("s1", "/w/app", { state: "running" })]);
        await until(() => f.app.cliHub.session(k1)?.state === "running", "s1 running");
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === k1)?.phase).toBe("working");
        expect(attention.snapshot().needsYou).toBe(0);
        // Back to idle -> decide returns; then a direct human send clears needs_user and notifies Bot.
        d1.sessions([wire("s1", "/w/app", { state: "idle" })]);
        await until(() => f.app.cliHub.session(k1)?.state === "idle", "s1 idle");
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === k1)?.phase).toBe("decide");
        await f.app.cliHub.send("owner-session-1", k1, "选 A");
        attention.flush();
        expect(f.app.store.get("SELECT status FROM bot_cli_dispatches WHERE id='d-decide-1'")?.status).toBe("cancelled");
        expect(attention.snapshot().needsYou).toBe(0);
        expect(attention.snapshot().sessions.find((s) => s.key === k1)?.phase).not.toBe("decide");
        expect(f.app.store.all("SELECT content FROM agent_messages WHERE bot_id=? AND content LIKE '%定方案%'", b1)).toHaveLength(1);
    });
    it("keeps unrelated automation silent and suppresses an error while a Bot is handling it (#5)", async () => {
        const f = await fixture({ graceMs: 0 });
        f.app.cliAttention.close();
        const d1 = await f.connect("mac-actors", [
            wire("s-team", "/w/team", { state: "idle" }),
            wire("s-sup", "/w/sup", { state: "idle" }),
            wire("s-bot-plain", "/w/bot", { state: "idle" }),
            wire("s-human-disp", "/w/hdisp", { state: "idle" }),
        ]);
        const [kTeam, kSup, kBotPlain, kHumanDisp] = [d1.key("s-team"), d1.key("s-sup"), d1.key("s-bot-plain"), d1.key("s-human-disp")];
        const b1 = f.bot("助手");
        let clock = 60_000;
        const attention = new CliAttention(f.app.store, f.app.cliHub, f.app.botLinks, () => { }, { clock: () => clock });
        cleanups.push(() => attention.close());
        // Team queued via workbench keeps its `team:*` actor on drain -> error & done do NOT trigger needsYou/unread.
        await f.app.cliWorkbench.submit("team:run-1:lead", kTeam, {
            delivery: "queue", text: "汇总结果", clientMessageId: "cm-team-1", requestId: "req-team-1",
        });
        await until(() => d1.ops("send").some((op) => op.args.ref === "claude:s-team"), "team queued sent");
        clock += 100;
        d1.turn("s-team", 1, "error", clock, "worker timeout");
        await until(() => f.app.cliHub.lastTurn(kTeam)?.turn === 1, "team turn ended");
        clock += ATTENTION_GRACE_MS;
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === kTeam)).toBeUndefined();
        expect(attention.snapshot().needsYou).toBe(0);
        // Supervisor and untitled Bot sends do NOT create done unread or error needsYou.
        await f.app.cliHub.send("supervisor", kSup, "继续");
        await f.app.cliHub.send(`bot:${b1}`, kBotPlain, "看一下状态");
        clock += 100;
        d1.send({ type: "cli.items", ref: "claude:s-sup", items: [
                { kind: "assistant", id: "auto-question", ts: clock - 1, text: "要不要继续？" },
            ] });
        d1.turn("s-sup", 1, "end", clock);
        d1.turn("s-bot-plain", 1, "error", clock, "api error");
        await until(() => f.app.cliHub.lastTurn(kBotPlain)?.turn === 1, "bot plain ended");
        clock += ATTENTION_GRACE_MS;
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === kSup)).toBeUndefined();
        expect(attention.snapshot().sessions.find((s) => s.key === kBotPlain)).toBeUndefined();
        expect(attention.snapshot().needsYou).toBe(0);
        expect(attention.snapshot().unread).toBe(0);
        // An explicit human send is still attributed to the user. A live dispatch
        // or review takes responsibility for the error until abandoned.
        f.app.store.insert("bot_cli_dispatches", {
            id: "d-active", bot_id: b1, session_key: kHumanDisp, title: "派活", done_when_json: "[]",
            status: "running", rework_count: 0, after_turn: 5, sent_at: clock, created_at: clock, updated_at: clock,
        });
        await f.app.cliHub.send("owner-web-session", kHumanDisp, "我自己问一句");
        clock += 100;
        d1.turn("s-human-disp", 1, "error", clock, "user turn failed");
        await until(() => f.app.cliHub.lastTurn(kHumanDisp)?.turn === 1, "human during dispatch ended");
        clock += ATTENTION_GRACE_MS;
        attention.flush();
        expect(f.app.store.get("SELECT turn_by_bot FROM cli_session_attention WHERE session_key=?", kHumanDisp)?.turn_by_bot).toBe(0);
        expect(attention.snapshot().sessions.find(s => s.key === kHumanDisp)?.phase).toBe("dispatched");
        expect(attention.snapshot().needsYou).toBe(0);
        f.app.store.run("UPDATE bot_cli_dispatches SET status='reviewing',updated_at=? WHERE id='d-active'", clock);
        attention.flush();
        expect(attention.snapshot().sessions.find(s => s.key === kHumanDisp)?.phase).toBe("reviewing");
        expect(attention.snapshot().needsYou).toBe(0);
        f.app.store.run("UPDATE bot_cli_dispatches SET status='cancelled',updated_at=? WHERE id='d-active'", clock);
        attention.flush();
        expect(attention.snapshot().sessions.find((s) => s.key === kHumanDisp)?.phase).toBe("error");
        expect(attention.snapshot().needsYou).toBe(1);
    });
    it("only calls global changed() on needsYou delta, cleans removed rows, leaves idle sessions out, enforces maxWait, and ignores unknown /seen (#7, #14)", async () => {
        const f = await fixture({ graceMs: 0 });
        f.app.cliAttention.close();
        const nowMs = 100 * 60 * 60_000;
        const oldMs = nowMs - 72 * 60 * 60_000;
        const d1 = await f.connect("mac-perf", [
            wire("s-recent", "/w/proj", { state: "idle", lastActivityAt: nowMs - 1000 }),
            wire("s-old", "/w/proj", { state: "idle", lastActivityAt: oldMs }),
            wire("s-drop", "/w/other", { state: "idle", lastActivityAt: nowMs - 500 }),
        ]);
        const [kRecent, kOld, kDrop] = [d1.key("s-recent"), d1.key("s-old"), d1.key("s-drop")];
        let clock = nowMs;
        let globalChanged = 0;
        const attention = new CliAttention(f.app.store, f.app.cliHub, f.app.botLinks, () => { globalChanged += 1; }, {
            debounceMs: 40,
            maxWaitMs: 90,
            clock: () => clock,
        });
        cleanups.push(() => attention.close());
        // Idle sessions without a dispatch stay out of the snapshot, recent or old, watched or not.
        const initial = attention.snapshot();
        expect(initial.sessions.some((s) => s.key === kRecent || s.key === kOld)).toBe(false);
        const unwatch = f.app.cliHub.subscribe(kOld, () => { });
        attention.flush();
        expect(attention.snapshot().sessions.some((s) => s.key === kOld)).toBe(false);
        unwatch();
        // Non-needsYou transition (done -> seen -> idle) pushes to listeners WITHOUT calling global changed().
        globalChanged = 0;
        clock += 100;
        d1.turn("s-drop", 1, "end", clock);
        await until(() => f.app.cliHub.lastTurn(kDrop)?.turn === 1, "drop turn");
        clock += ATTENTION_GRACE_MS;
        attention.flush();
        expect(attention.snapshot().unread).toBe(1);
        expect(globalChanged).toBe(0);
        // needsYou transition (error) DOES call global changed().
        clock += 100;
        d1.turn("s-drop", 2, "error", clock, "boom");
        await until(() => f.app.cliHub.lastTurn(kDrop)?.turn === 2, "drop error turn");
        clock += ATTENTION_GRACE_MS;
        attention.flush();
        expect(attention.snapshot().needsYou).toBe(1);
        expect(globalChanged).toBe(1);
        // #14: seen() on an unknown key does NOT insert a row into cli_session_attention.
        const unknownKey = `${d1.id}:claude:nonexistent`;
        attention.seen(unknownKey);
        expect(f.app.store.get("SELECT * FROM cli_session_attention WHERE session_key=?", unknownKey)).toBeUndefined();
        // Removing a session deletes its row from cli_session_attention.
        expect(f.app.store.get("SELECT * FROM cli_session_attention WHERE session_key=?", kDrop)).toBeDefined();
        d1.sessions([wire("s-recent", "/w/proj", { state: "idle", lastActivityAt: nowMs - 1000 }), wire("s-old", "/w/proj", { state: "idle", lastActivityAt: oldMs })], { full: true });
        await until(() => f.app.cliHub.session(kDrop) === null, "s-drop removed");
        expect(f.app.store.get("SELECT * FROM cli_session_attention WHERE session_key=?", kDrop)).toBeUndefined();
        // Debounce maxWait guarantees flush even under continuous notify() bursts.
        let pushes = 0;
        const off = attention.onChange(() => { pushes += 1; });
        clock += 100;
        d1.turn("s-recent", 1, "end", clock);
        await until(() => f.app.cliHub.lastTurn(kRecent)?.turn === 1, "recent turn");
        clock += ATTENTION_GRACE_MS;
        // Repeatedly schedule every 20ms (< 40ms debounce) while advancing clock past maxWaitMs (90ms).
        for (let i = 0; i < 6; i++) {
            clock += 25;
            attention.notify();
            await wait(20);
        }
        expect(pushes).toBeGreaterThanOrEqual(1);
        off();
    });
    it("prefers workbench titles and full cached replies over head-truncated ledger tails for mobile projections", async () => {
        const f = await fixture();
        const { cliAttention: attention, cliHub: hub } = f.app;
        const device = await f.connect("mac-mobile-proj", [
            wire("s-full", "/w/app", { title: "我想让你看一下为什么还要回到bot里面开启回复提醒啊，其次是锁屏通知" }),
            wire("s-tail", "/w/app", { title: "我想让你看一下为什么通知摘要从中间截断了" }),
            wire("s-380", "/w/app", { title: "380 字完整答复测试" }),
            wire("s-400", "/w/app", { title: "400 字完整答复测试" }),
        ]);
        fakeTime(attention);
        const fullKey = device.key("s-full");
        const tailKey = device.key("s-tail");
        const complete380Key = device.key("s-380");
        const complete400Key = device.key("s-400");
        f.app.store.run("INSERT INTO cli_agent_workbench(id,session_key,kind,title,created_at,updated_at) VALUES('wb-full',?,'main','移动端通知总开关',1,1)", fullKey);
        const longBody = "已完成。\n\n" + "先检查了推送注册与本地兜底路径。".repeat(30) + "\n\n结论：已统一消息通知总开关并独立展示完成结果。";
        const tailSlice = Array.from(longBody).slice(-400).join("");
        const send = (ref, message) => hub.fromDevice(device.id, { ref, ...message });
        // Watched session with full recent item matching the 400-char ledger tail uses the clean full reply + workbench title.
        send("claude:s-full", { type: "cli.items", items: [{ kind: "assistant", id: "m-full", ts: 1995, text: longBody, replyPhase: "final" }] });
        send("claude:s-full", { type: "cli.turn", turn: 1, reason: "end", endedAt: 2000 });
        send("claude:s-full", { type: "cli.turns", deviceNow: 2010, turns: [{
                    turnId: "t-full", startedAt: 1500, endedAt: 2000, outcome: "end", prompt: "检查", reply: tailSlice,
                    plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [],
                }] });
        // Unwatched session with only a 400-char tail-sliced ledger drops the chopped head cleanly and strips title lead-in.
        const choppedTail = "半截上下文被截断在这里。\n" + "排查详情。".repeat(75) + "\n结论：锁屏摘要不再从中间截断。";
        send("claude:s-tail", { type: "cli.turn", turn: 1, reason: "end", endedAt: 2000 });
        send("claude:s-tail", { type: "cli.turns", deviceNow: 2010, turns: [{
                    turnId: "t-tail", startedAt: 1500, endedAt: 2000, outcome: "end", prompt: "检查", reply: Array.from(choppedTail).slice(-400).join(""),
                    plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [],
                }] });
        // Unwatched sessions with complete replies at and below the 400-cp ledger limit must NOT drop line 0.
        const complete380FirstLine = "第一句是完整结果，共核对 12 项配置全部通过。";
        const complete380Reply = `${complete380FirstLine}\n${"补充说明。".repeat(70)}`;
        expect(Array.from(complete380Reply).length).toBeGreaterThan(360);
        expect(Array.from(complete380Reply).length).toBeLessThan(400);
        send("claude:s-380", { type: "cli.turn", turn: 1, reason: "end", endedAt: 2000 });
        send("claude:s-380", { type: "cli.turns", deviceNow: 2010, turns: [{
                    turnId: "t-380", startedAt: 1500, endedAt: 2000, outcome: "end", prompt: "检查", reply: complete380Reply,
                    plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [],
                }] });
        const complete400FirstLine = "恰好四百字符的完整答复，第一行不能被误判为截断而丢失。";
        const complete400Reply = `${complete400FirstLine}\n${"补充信息。".repeat(67)}${"补".repeat(37)}`;
        expect(Array.from(complete400Reply).length).toBe(400);
        send("claude:s-400", { type: "cli.turn", turn: 1, reason: "end", endedAt: 2100 });
        send("claude:s-400", { type: "cli.turns", deviceNow: 2110, turns: [{
                    turnId: "t-400", startedAt: 2050, endedAt: 2100, outcome: "end", prompt: "再次检查", reply: complete400Reply,
                    plan: { done: [], doing: null, completed: 0, total: 0 }, events: [], tools: [],
                }] });
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        const byKey = new Map(attention.snapshot().sessions.map(s => [s.key, s]));
        expect(byKey.get(fullKey)).toMatchObject({
            phase: "done",
            mobileTitle: "移动端通知总开关",
            mobilePreview: "结论：已统一消息通知总开关并独立展示完成结果。",
        });
        expect(byKey.get(tailKey)).toMatchObject({
            phase: "done",
            mobileTitle: "为什么通知摘要从中间截断了",
            mobilePreview: "结论：锁屏摘要不再从中间截断。",
        });
        expect(byKey.get(complete380Key)?.mobilePreview?.startsWith(complete380FirstLine)).toBe(true);
        expect(byKey.get(complete400Key)?.mobilePreview?.startsWith(complete400FirstLine)).toBe(true);
    });
    it("backfills mobile_seen_at from seen_at in migration 119 without replaying old turns", () => {
        const dir = mkdtempSync(path.join(os.tmpdir(), "nex-attention-m119-"));
        cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
        const key = randomBytes(32);
        let store = new CoreStore(dir, key, "synthetic");
        cleanups.push(() => store.close());
        store.db.exec(`ALTER TABLE cli_session_attention DROP COLUMN mobile_seen_at;
      DELETE FROM schema_migrations WHERE version = 119;`);
        store.run(`INSERT INTO cli_session_attention(session_key, workspace_id, owner_user_id, turn_ended_at, turn_device_ended_at, turn_reason, turn_by_bot, seen_at)
       VALUES('dev-1:claude:old', ?, ?, 1000, 999, 'end', 0, 2000)`, store.workspace, store.owner);
        store.close();
        store = new CoreStore(dir, key, "synthetic");
        expect(store.all("SELECT version FROM schema_migrations WHERE version=119")).toHaveLength(1);
        const row = store.get("SELECT seen_at, mobile_seen_at FROM cli_session_attention WHERE session_key='dev-1:claude:old'");
        expect(row).toEqual({ seen_at: 2000, mobile_seen_at: 2000 });
    });
    it("preserves main-session completion and error after desktop-auto seen, excludes non-root/asked without residue, and never replays on expiry or restart", async () => {
        const f = await fixture();
        const { cliAttention: attention, cliHub: hub, cliRoutes, cliWorkbench, store } = f.app;
        const device = await f.connect("Studio Mac", [
            wire("s-main", "/w/app", { title: "帮我排查通知链路" }),
            wire("s-error", "/w/app", { title: "帮我检查部署脚本" }),
            wire("s-asked", "/w/app", { title: "确认发版时间" }),
            wire("s-race", "/w/app", { title: "竞态验证会话" }),
            wire("s-all", "/w/app", { title: "全部已读验证" }),
            wire("s-resume", "/w/app", { title: "继续运行验证" }),
            wire("s-fork", "/w/app", { title: "分支子会话" }),
            wire("s-worker", "/w/app", { title: "协作子任务" }),
            wire("s-after", "/w/app", { title: "超时后电脑已读" }),
            wire("s-expire", "/w/app", { title: "过期不回放验证" }),
            wire("s-restart", "/w/app", { title: "重启不回放验证" }),
        ]);
        const mainKey = device.key("s-main");
        const errorKey = device.key("s-error");
        const askedKey = device.key("s-asked");
        const raceKey = device.key("s-race");
        const allKey = device.key("s-all");
        const resumeKey = device.key("s-resume");
        const forkKey = device.key("s-fork");
        const workerKey = device.key("s-worker");
        const afterKey = device.key("s-after");
        const expireKey = device.key("s-expire");
        const restartKey = device.key("s-restart");
        // Legal child session fixtures:
        // 1) Workbench fork child via cliWorkbench (obeys CHECK kind IN ('main','fork','side')).
        const parentWb = cliWorkbench.resolve(mainKey);
        const forkWb = cliWorkbench.branch(String(parentWb.id), "req-fork-desktop-auto", { kind: "fork", title: "分支子会话" });
        cliWorkbench.bind(String(forkWb.id), forkKey);
        // 2) Real multi-agent collaboration worker row.
        const setupAt = Date.now();
        store.insert("cli_team_runs", {
            id: "run-desktop-auto", lead_key: mainKey, device_id: device.id, title: "协作任务", cwd: "/w/app",
            status: "active", limits_json: "{}", created_at: setupAt, updated_at: setupAt,
        });
        store.insert("cli_team_workers", {
            id: "worker-desktop-auto", run_id: "run-desktop-auto", name: "claude-1", engine: "claude",
            device_id: device.id, session_key: workerKey, cwd: "/w/app", permissions: "ask",
            status: "active", created_at: setupAt, updated_at: setupAt,
        });
        // Validate real HTTP 400 rejection on real timers before entering fakeTime.
        expect((await f.http("cli-agents/seen", { key: mainKey, source: "bogus" })).status).toBe(400);
        expect((await f.http("cli-agents/seen", { all: true, source: "desktop-auto" })).status).toBe(400);
        fakeTime(attention);
        const seenRoute = (data) => cliRoutes.handle({
            method: "POST",
            pathname: "/api/cli-agents/seen",
            search: new URLSearchParams(),
            sessionId: store.session,
            owner: true,
            data,
        });
        const attentionRow = (key) => store.get("SELECT turn_ended_at, seen_at, mobile_seen_at FROM cli_session_attention WHERE session_key=?", key);
        // Watch sessions so pendingResult / mobilePendingResult surface during grace.
        const unwatch = [mainKey, errorKey, askedKey, raceKey, allKey, resumeKey, forkKey, workerKey].map(k => hub.subscribe(k, () => { }));
        cleanups.push(() => { for (const off of unwatch)
            off(); });
        const seenEvents = [];
        const offAttention = attention.onChange((snap) => {
            seenEvents.push({
                unread: snap.unread,
                needsYou: snap.needsYou,
                mobileCompletions: snap.mobileCompletions?.map(v => ({
                    key: v.key,
                    phase: v.phase,
                    counted: v.counted,
                    mobileTitle: v.mobileTitle,
                    mobileSubtitle: v.mobileSubtitle,
                    mobilePreview: v.mobilePreview,
                })),
            });
        });
        cleanups.push(offAttention);
        const completeTurn = (ref, opts) => {
            if (opts.reply !== undefined) {
                hub.fromDevice(device.id, {
                    ref,
                    type: "cli.items",
                    items: [{ kind: "assistant", id: `m-${ref}-${opts.turn}-${opts.endedAt}`, ts: opts.endedAt - 5, text: opts.reply, replyPhase: "final" }],
                });
            }
            hub.fromDevice(device.id, {
                ref,
                type: "cli.turn",
                turn: opts.turn,
                reason: opts.error !== undefined ? "error" : "end",
                endedAt: opts.endedAt,
                ...(opts.error !== undefined ? { error: opts.error } : {}),
            });
        };
        completeTurn("claude:s-main", { turn: 1, endedAt: 2_000, reply: "结论：已修复电脑自动已读吞掉手机提醒的问题。" });
        completeTurn("claude:s-error", { turn: 1, endedAt: 2_000, error: "HTTP 502" });
        completeTurn("claude:s-asked", { turn: 1, endedAt: 2_000, reply: "检查完毕，要现在发布吗？" });
        completeTurn("claude:s-race", { turn: 1, endedAt: 2_000, reply: "结论：竞态测试结果。" });
        completeTurn("claude:s-all", { turn: 1, endedAt: 2_000, reply: "结论：全部已读测试结果。" });
        completeTurn("claude:s-resume", { turn: 1, endedAt: 2_000, reply: "结论：继续运行前的旧结果。" });
        completeTurn("claude:s-fork", { turn: 1, endedAt: 2_000, reply: "结论：分支子会话不应触发手机提醒。" });
        completeTurn("claude:s-worker", { turn: 1, endedAt: 2_000, reply: "结论：协作子任务不应触发手机提醒。" });
        vi.advanceTimersByTime(500);
        // `.asked` surfaces immediately with no 20s grace.
        expect(attention.snapshot().sessions.find(s => s.key === askedKey)?.phase).toBe("asked");
        // Desktop auto-marks all sessions seen during the 20s grace window.
        for (const key of [mainKey, errorKey, askedKey, raceKey, allKey, resumeKey, forkKey, workerKey]) {
            expect(await seenRoute({ key, source: "desktop-auto" })).toEqual({ status: 200, body: { ok: true } });
        }
        // A second desktop window auto-marking the same main/error turns during grace must not cancel mobile alerts.
        expect(await seenRoute({ key: mainKey, source: "desktop-auto" })).toEqual({ status: 200, body: { ok: true } });
        expect(await seenRoute({ key: errorKey, source: "desktop-auto" })).toEqual({ status: 200, body: { ok: true } });
        const afterDesktopAuto = attention.snapshot();
        expect(afterDesktopAuto.unread).toBe(0);
        expect(afterDesktopAuto.needsYou).toBe(0);
        const byKeyDuringGrace = new Map(afterDesktopAuto.sessions.map(s => [s.key, s]));
        expect(byKeyDuringGrace.get(mainKey)).toMatchObject({ phase: "idle", mobilePendingResult: true });
        expect(byKeyDuringGrace.get(mainKey)?.pendingResult).toBeUndefined();
        expect(byKeyDuringGrace.get(errorKey)).toMatchObject({ phase: "idle", mobilePendingResult: true });
        expect(byKeyDuringGrace.get(errorKey)?.pendingResult).toBeUndefined();
        expect(byKeyDuringGrace.get(raceKey)).toMatchObject({ phase: "idle", mobilePendingResult: true });
        expect(byKeyDuringGrace.get(askedKey)).toBeUndefined();
        expect(byKeyDuringGrace.get(forkKey)).toBeUndefined();
        expect(byKeyDuringGrace.get(workerKey)).toBeUndefined();
        // Non-root and already-notified `.asked` sessions immediately advance mobile_seen_at (no permanent residue).
        for (const key of [askedKey, forkKey, workerKey]) {
            const row = attentionRow(key);
            expect(Number(row?.mobile_seen_at)).toBeGreaterThanOrEqual(Number(row?.turn_ended_at));
        }
        // Race: phone opens s-race during grace and sends source="mobile" -> cancels its mobile alert.
        vi.advanceTimersByTime(2_000);
        expect(await seenRoute({ key: raceKey, source: "mobile" })).toEqual({ status: 200, body: { ok: true } });
        expect(attention.snapshot().sessions.find(s => s.key === raceKey)).toBeUndefined();
        expect(Number(attentionRow(raceKey)?.mobile_seen_at)).toBeGreaterThanOrEqual(Number(attentionRow(raceKey)?.turn_ended_at));
        // Session s-resume starts running again during grace -> cancels old turn's mobile alert.
        hub.fromDevice(device.id, {
            type: "cli.sessions", full: false, upserts: [wire("s-resume", "/w/app", { state: "running" })], removes: [], seq: ++seq,
        });
        vi.advanceTimersByTime(500);
        expect(Number(attentionRow(resumeKey)?.mobile_seen_at)).toBeGreaterThanOrEqual(Number(attentionRow(resumeKey)?.turn_ended_at));
        // Let s-error, s-all, and s-main mature past 20s grace while desktop stays read.
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        const emitted = seenEvents.flatMap(e => e.mobileCompletions ?? []);
        expect(emitted.map(e => e.key)).toEqual([errorKey, allKey, mainKey]);
        expect(emitted[0]).toMatchObject({
            key: errorKey,
            phase: "error",
            counted: true,
            mobileTitle: "部署脚本",
            mobileSubtitle: "Studio Mac",
            mobilePreview: "HTTP 502",
        });
        expect(emitted[2]).toMatchObject({
            key: mainKey,
            phase: "done",
            counted: false,
            mobileTitle: "排查通知链路",
            mobileSubtitle: "Studio Mac",
            mobilePreview: "结论：已修复电脑自动已读吞掉手机提醒的问题。",
        });
        expect(attention.snapshot().unread).toBe(0);
        expect(attention.snapshot().needsYou).toBe(0);
        // Emitted rows immediately consume mobile_seen_at so subsequent recomputes never replay.
        for (const key of [errorKey, allKey, mainKey]) {
            const row = attentionRow(key);
            expect(Number(row?.mobile_seen_at)).toBeGreaterThanOrEqual(Number(row?.turn_ended_at));
        }
        const countBefore = seenEvents.filter(e => (e.mobileCompletions?.length ?? 0) > 0).length;
        attention.flush();
        expect(seenEvents.filter(e => (e.mobileCompletions?.length ?? 0) > 0).length).toBe(countBefore);
        // Explicit seenAll during grace suppresses a desktop-auto-seen main session.
        completeTurn("claude:s-all", { turn: 2, endedAt: 50_000, reply: "结论：这次会被全部已读抑制。" });
        vi.advanceTimersByTime(500);
        expect(await seenRoute({ key: allKey, source: "desktop-auto" })).toEqual({ status: 200, body: { ok: true } });
        expect(await seenRoute({ all: true })).toEqual({ status: 200, body: { ok: true } });
        seenEvents.length = 0;
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(seenEvents.flatMap(e => e.mobileCompletions ?? [])).toEqual([]);
        // Desktop auto-seen AFTER 20s grace (normal done already surfaced) clears both desktop and mobile without re-emitting.
        completeTurn("claude:s-after", { turn: 1, endedAt: 90_000, reply: "结论：超过 20 秒后在电脑查看。" });
        vi.advanceTimersByTime(ATTENTION_GRACE_MS + 1_000);
        expect(attention.snapshot().sessions.find(s => s.key === afterKey)).toMatchObject({
            phase: "done",
            mobileSubtitle: "Studio Mac",
        });
        seenEvents.length = 0;
        expect(await seenRoute({ key: afterKey, source: "desktop-auto" })).toEqual({ status: 200, body: { ok: true } });
        expect(attention.snapshot().sessions.find(s => s.key === afterKey)).toBeUndefined();
        expect(seenEvents.flatMap(e => e.mobileCompletions ?? [])).toEqual([]);
        expect(Number(attentionRow(afterKey)?.mobile_seen_at)).toBeGreaterThanOrEqual(Number(attentionRow(afterKey)?.turn_ended_at));
        // Expired desktop-auto pending result (e.g. host sleep past grace + max delay) retires without replaying.
        completeTurn("claude:s-expire", { turn: 1, endedAt: 130_000, reply: "结论：过期后不应回放。" });
        vi.advanceTimersByTime(500);
        expect(await seenRoute({ key: expireKey, source: "desktop-auto" })).toEqual({ status: 200, body: { ok: true } });
        expect(Number(attentionRow(expireKey)?.mobile_seen_at)).toBeLessThan(Number(attentionRow(expireKey)?.turn_ended_at));
        seenEvents.length = 0;
        vi.setSystemTime(Date.now() + ATTENTION_GRACE_MS + MOBILE_PENDING_MAX_DELAY_MS + 5_000);
        attention.flush();
        expect(seenEvents.flatMap(e => e.mobileCompletions ?? [])).toEqual([]);
        expect(Number(attentionRow(expireKey)?.mobile_seen_at)).toBeGreaterThanOrEqual(Number(attentionRow(expireKey)?.turn_ended_at));
        // Core restart retires pre-restart desktop-auto pending rows instead of replaying after boot.
        completeTurn("claude:s-restart", { turn: 1, endedAt: 170_000, reply: "结论：重启后不应回放。" });
        vi.advanceTimersByTime(500);
        expect(await seenRoute({ key: restartKey, source: "desktop-auto" })).toEqual({ status: 200, body: { ok: true } });
        expect(Number(attentionRow(restartKey)?.mobile_seen_at)).toBeLessThan(Number(attentionRow(restartKey)?.turn_ended_at));
        const restarted = new CliAttention(store, hub, f.app.botLinks, () => { }, { debounceMs: 30 });
        cleanups.push(() => restarted.close());
        expect(Number(attentionRow(restartKey)?.mobile_seen_at)).toBeGreaterThanOrEqual(Number(attentionRow(restartKey)?.turn_ended_at));
        vi.advanceTimersByTime(ATTENTION_GRACE_MS);
        expect(restarted.snapshot().mobileCompletions).toBeUndefined();
    });
});
