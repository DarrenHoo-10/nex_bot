import { appendFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CliAgentBridge } from "./bridge.ts";
import { FakeHc } from "./fake-hc.ts";
import { HcError } from "./hc.ts";
const id = "019a0000-0000-7000-8000-000000000037";
const empty = "  1. first point\n  2. second point\n› Ask a follow-up question\n  GPT-6.2 · fixture\n  ? for shortcuts";
const cleanups = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0))
    await cleanup(); });
// A restored fake terminal and an isolated rollout. No real CLI, daemon,
// user configuration, personal hooks or external service.
async function fixture(labelled, codexInputReadyMs = 600, codexReceiptMs = 100) {
    const root = mkdtempSync(path.join(os.tmpdir(), "cli-codex-fallback-"));
    const home = path.join(root, "codex");
    const day = new Date().toISOString().slice(0, 10).split("-");
    const folder = path.join(home, "sessions", ...day);
    mkdirSync(folder, { recursive: true });
    const file = path.join(folder, `rollout-${day.join("-")}T00-00-00-${id}.jsonl`);
    writeFileSync(file, JSON.stringify({ timestamp: new Date().toISOString(), type: "session_meta", payload: { id, cwd: root, source: "cli", cli_version: "0.177.3" } }) + "\n");
    const event = (payload) => appendFileSync(file, JSON.stringify({ type: "event_msg", payload }) + "\n");
    const record = (message) => event({ type: "user_message", thread_id: id, message });
    const hc = new FakeHc();
    if (labelled)
        hc.onRun = terminal => { terminal.labels["nexbot.codex-first-input"] = "1"; };
    const fallback = vi.fn(async (_target, _check) => false);
    const bridge = new CliAgentBridge({
        dir: root, hc, binary: null, homedir: root, claudeDirs: [path.join(root, "claude")], codexHomes: [home],
        env: { CODEX_HOME: home, ANTIGRAVITY_CLI_CONFIG_DIR: path.join(root, "agy") },
        pluginDir: null, screenPromptMs: 0, hibernate: false, resolveCli: async () => path.join(root, "codex.exe"),
        cliVersion: async () => "codex-cli 0.177.3", codexHasNoDaemonFlag: async () => true,
        discovery: { codex: { writer: () => "no" }, coalesceMs: 0 }, codexDaemon: { detect: async () => false },
        managedCodexQueue: fallback, codexQueueEmpty: async () => false, codexInputReadyMs, codexReceiptMs,
        systemProxy: async () => ({}), endProcess: async (pid) => hc.killPid(pid),
    });
    cleanups.push(async () => { await bridge.detach(); rmSync(root, { recursive: true, force: true }); });
    const replies = [];
    await bridge.prepare();
    bridge.setScope("https://core.test", "fixture");
    bridge.link({ json(message) { if (message.type === "cli.reply")
            replies.push(message); return true; }, binary: () => true });
    // A scanned terminal cannot accept input. Use the actual launch path to establish ownership.
    await vi.waitFor(() => expect(bridge.sessions().some(row => row.nativeId === id)).toBe(true));
    bridge.handle({ type: "cli.op", opId: "resume", op: "continue", args: { ref: `codex:${id}` }, deadlineMs: 10_000 });
    await vi.waitFor(() => expect(replies.length).toBe(1), { timeout: 3000 });
    const resumed = replies.shift();
    expect(resumed.ok).toBe(true);
    const address = resumed.result.terminal;
    const terminal = hc.terminals.get(address);
    terminal.screen = empty;
    terminal.status = { state: "idle", app: "codex" };
    await vi.waitFor(() => expect(bridge.sessions().some(row => row.terminal === address)).toBe(true), { timeout: 3000 });
    const call = async (opId, text, clientMessageId) => {
        bridge.handle({ type: "cli.op", opId, op: "send", args: { ref: `codex:${id}`, text, ...(clientMessageId ? { clientMessageId } : {}) }, deadlineMs: 10_000 });
        await vi.waitFor(() => expect(replies.some(reply => reply.opId === opId)).toBe(true), { timeout: 3000 });
        return replies.splice(replies.findIndex(reply => reply.opId === opId), 1)[0];
    };
    const interrupt = async (opId) => {
        bridge.handle({ type: "cli.op", opId, op: "interrupt", args: { ref: `codex:${id}` }, deadlineMs: 10_000 });
        await vi.waitFor(() => expect(replies.length).toBe(1), { timeout: 3000 });
        return replies.shift();
    };
    return { hc, terminal, call, interrupt, record, event, replies, fallback, bridge };
}
describe("managed Codex terminal fallback", () => {
    it.each([true, false])("guards later pastes even after a receipt; first-input label: %s", async (labelled) => {
        const { hc, terminal, call, record } = await fixture(labelled);
        const guarded = hc.sendGuarded.bind(hc);
        hc.sendGuarded = async (params, options) => {
            const result = await guarded(params, options);
            record(params.text);
            return result;
        };
        expect(await call("initial", "first")).toMatchObject({ ok: true, result: { delivery: "confirmed" } });
        terminal.screen = "› private draft\n  ? for shortcuts";
        expect(await call("draft", "follow-up")).toMatchObject({ ok: false, error: { code: "read_only", message: "Codex 输入框可能有草稿" } });
        terminal.screen = empty + "\n  Enter to confirm · Esc to cancel";
        expect(await call("modal", "another")).toMatchObject({ ok: false, error: { code: "read_only", message: "请先处理 Codex 终端提示" } });
        expect(terminal.sent).toEqual([{ terminal: terminal.address, text: "first", if: "idle" }]);
        expect(terminal.pressed).toEqual([]);
    });
    it("ignores a late record during preflight and never writes twice on an identical operation", async () => {
        const { hc, terminal, call, record, fallback } = await fixture(true);
        const read = hc.read.bind(hc);
        let frames = 0;
        hc.read = async (address) => {
            if (++frames === 2)
                record("same");
            return read(address);
        };
        const reply = await call("once", "same");
        expect(reply).toMatchObject({ ok: true, result: { delivery: "unconfirmed", started: false } });
        record("same");
        expect(await call("once", "same")).toEqual(reply);
        expect(fallback).toHaveBeenCalledTimes(1);
        expect(terminal.sent).toHaveLength(1);
        hc.drafts.add(terminal.address);
        expect(await call("ambiguous", "later")).toMatchObject({ ok: false, error: { code: "unknown" } });
        expect(terminal.sent).toHaveLength(1);
        expect(terminal.pressed).toEqual([]);
    });
    it("retries pre-write startup refusals from herdr-core during Codex cold start", async () => {
        const { hc, terminal, call, record, bridge } = await fixture(true, 3000);
        const internals = bridge;
        internals.terminals.get(terminal.address).registeredAt = Date.now();
        const guarded = hc.sendGuarded.bind(hc);
        let attempts = 0;
        hc.sendGuarded = async (params, options) => {
            attempts++;
            if (attempts === 1) {
                await options?.beforeSend?.();
                throw new HcError("unavailable", `${terminal.address} is still starting: its output has not settled`, `nothing was typed; check hc read ${terminal.address}, then retry`);
            }
            const result = await guarded(params, options);
            record(params.text);
            return result;
        };
        const reply = await call("cold-start", "review task");
        expect(reply).toMatchObject({ ok: true, result: { delivery: "confirmed" } });
        expect(attempts).toBe(2);
        expect(terminal.sent).toEqual([{ terminal: terminal.address, text: "review task", if: "idle" }]);
    });
    it("refuses incomplete frames without pasting or pressing Enter", async () => {
        const { hc, terminal, call } = await fixture(true);
        const read = hc.read.bind(hc);
        hc.read = async (address) => ({ ...(await read(address)), complete: false });
        expect(await call("refreshing", "send while repainting")).toMatchObject({ ok: false, error: { code: "read_only" } });
        expect(terminal.sent).toHaveLength(0);
        expect(terminal.pressed).toHaveLength(0);
    });
    it("replays the durable client receipt instead of pasting a duplicate after a lost op reply", async () => {
        const { hc, terminal, call, record } = await fixture(true);
        const guarded = hc.sendGuarded.bind(hc);
        hc.sendGuarded = async (params, options) => {
            const result = await guarded(params, options);
            record(params.text);
            return result;
        };
        const [first, simultaneous] = await Promise.all([
            call("first-op", "same client message", "client-message-1"),
            call("parallel-op", "same client message", "client-message-1"),
        ]);
        expect(first).toMatchObject({ ok: true, result: { delivery: "confirmed" } });
        expect(simultaneous).toEqual({ ...first, opId: "parallel-op" });
        const retry = await call("retry-op", "same client message", "client-message-1");
        expect(retry).toEqual({ ...first, opId: "retry-op" });
        expect(await call("wrong-op", "different", "client-message-1")).toMatchObject({ ok: false, error: { code: "conflict" } });
        expect(terminal.sent).toHaveLength(1);
    });
    it("keeps a follow-up unsent after interruption when the native queue still has work", async () => {
        const { hc, terminal, call, interrupt, record } = await fixture(true);
        const guarded = hc.sendGuarded.bind(hc);
        hc.sendGuarded = async (params, options) => {
            const result = await guarded(params, options);
            record(params.text);
            return result;
        };
        expect(await call("initial", "first")).toMatchObject({ ok: true, result: { delivery: "confirmed" } });
        expect(await interrupt("stop")).toMatchObject({ ok: true, result: { outcome: "interrupted" } });
        expect(await call("follow-up", "continue")).toMatchObject({ ok: false, error: { code: "read_only" } });
        expect(terminal.sent.map((entry) => entry.text)).toEqual(["first"]);
    });
    it("presses Enter again when a single-line message stays in the input box after Stop", async () => {
        const { hc, terminal, call, interrupt, record } = await fixture(true, 600, 2000);
        expect(await interrupt("stop")).toMatchObject({ ok: true });
        terminal.turn = 3;
        hc.onSend = (_terminal, params) => { terminal.screen = `› ${params.text}\n  ? for shortcuts`; };
        hc.onKeys = () => { terminal.screen = empty; record("continue here"); };
        expect(await call("follow-up", "continue here")).toMatchObject({ ok: true, result: { delivery: "confirmed" } });
        expect(terminal.sent).toHaveLength(1);
        expect(terminal.pressed).toEqual(["enter"]);
    });
    it("retries a send that herdr-core refused before typing while Codex was leaving the stopped turn", async () => {
        const { hc, terminal, call, interrupt, record } = await fixture(true, 3000);
        expect(await interrupt("stop")).toMatchObject({ ok: true });
        const guarded = hc.sendGuarded.bind(hc);
        let attempts = 0;
        hc.sendGuarded = async (params, options) => {
            if (++attempts === 1) {
                await options?.beforeSend?.();
                throw new HcError("status_mismatch", "the terminal is working", "nothing was typed");
            }
            const result = await guarded(params, options);
            record(params.text);
            return result;
        };
        expect(await call("follow-up", "continue")).toMatchObject({ ok: true, result: { delivery: "confirmed" } });
        expect(attempts).toBe(2);
        expect(terminal.sent).toHaveLength(1);
    });
    it("does not press Esc for a Stop that arrives after the turn ended", async () => {
        const { terminal, interrupt, record, event } = await fixture(true);
        event({ type: "task_started", turn_id: "one" });
        record("first");
        event({ type: "task_complete", turn_id: "one" });
        expect(await interrupt("late-stop")).toMatchObject({ ok: true, result: { outcome: "stopped" } });
        expect(terminal.interrupts).toBe(0);
    });
    it("waits for a message in Codex's own queue to start before it reports a Stop", async () => {
        const { terminal, call, event, record, replies, bridge, fallback } = await fixture(true);
        fallback.mockImplementation(async (_target, check) => { await check(); return true; });
        event({ type: "task_started", turn_id: "one" });
        event({ type: "task_complete", turn_id: "one" });
        expect(await call("queued", "go on")).toMatchObject({ ok: true, result: { nativeQueued: true } });
        bridge.handle({ type: "cli.op", opId: "stop", op: "interrupt", args: { ref: `codex:${id}` }, deadlineMs: 10_000 });
        await new Promise(resolve => setTimeout(resolve, 400));
        expect(replies).toEqual([]);
        expect(terminal.interrupts).toBe(0);
        event({ type: "task_started", turn_id: "two" });
        record("go on");
        await vi.waitFor(() => expect(replies.find(reply => reply.opId === "stop")).toMatchObject({ ok: true, result: { outcome: "interrupted" } }), { timeout: 3000 });
        expect(terminal.interrupts).toBe(1);
    });
    it("does not claim a Stop for a queued message that never started", async () => {
        const { terminal, call, event, replies, bridge, fallback } = await fixture(true);
        fallback.mockImplementation(async (_target, check) => { await check(); return true; });
        event({ type: "task_started", turn_id: "one" });
        event({ type: "task_complete", turn_id: "one" });
        await call("queued", "go on");
        bridge.handle({ type: "cli.op", opId: "stop", op: "interrupt", args: { ref: `codex:${id}` }, deadlineMs: 2500 });
        await vi.waitFor(() => expect(replies.find(reply => reply.opId === "stop")).toMatchObject({ ok: false, error: { code: "busy" } }), { timeout: 3000 });
        expect(terminal.interrupts).toBe(0);
    });
    it("still presses Esc when Stop cuts into a send the transcript does not show yet", async () => {
        const { hc, terminal, event, replies, bridge } = await fixture(true, 3000);
        event({ type: "task_started", turn_id: "one" });
        event({ type: "task_complete", turn_id: "one" });
        const guarded = hc.sendGuarded.bind(hc);
        let typed = false;
        let release;
        const held = new Promise(resolve => { release = resolve; });
        hc.sendGuarded = async (params, options) => {
            const result = await guarded(params, options);
            typed = true;
            await held;
            return result;
        };
        const ref = `codex:${id}`;
        bridge.handle({ type: "cli.op", opId: "sending", op: "send", args: { ref, text: "go on" }, deadlineMs: 10_000 });
        await vi.waitFor(() => expect(typed).toBe(true), { timeout: 3000 });
        bridge.handle({ type: "cli.op", opId: "stop", op: "interrupt", args: { ref }, deadlineMs: 10_000 });
        release();
        await vi.waitFor(() => expect(replies.find(reply => reply.opId === "stop")).toMatchObject({ ok: true, result: { outcome: "interrupted" } }), { timeout: 3000 });
        expect(terminal.interrupts).toBe(1);
    });
});
