import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import { cliSummaryFailureKindsSchema } from "./schema.ts";
import { CoreStore, hash } from "../store.ts";
import { BudgetSpent, checkSummaryBudget, memoryUsage } from "../assistant-model.ts";
import { saveTurns } from "./timeline.ts";
import { DAY_MS } from "../../../shared/cli-timeline.ts";
import { parseSessionSummary, SessionSummaries, SUMMARY_MAX_OUTPUT } from "./session-summary.ts";
const sample = { goal: "发布预览", done: ["完成审查"], now: "等待确认", next: "" };
const cleanups = [];
afterEach(async () => {
    for (const clean of cleanups.splice(0).reverse())
        await clean();
    vi.useRealTimers();
});
function fixture() {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-05T05:00:00Z"));
    const dir = mkdtempSync(join(tmpdir(), "cli-summary-")), key = randomBytes(32);
    let store = new CoreStore(dir, key, "fixture");
    const connectionId = store.saveConnection({ name: "Fixture", provider: "openai", endpoint: "https://fixture.invalid/v1",
        apiKey: "synthetic", defaultModel: "small" });
    const bot = store.createBot("Bot"), selection = { connectionId, model: "small" };
    let reply = JSON.stringify(sample);
    let inFlight = 0, peak = 0;
    const requests = [];
    const service = () => new SessionSummaries(store, () => { }, async (_, args) => {
        requests.push(JSON.parse(args.content));
        expect(args).toMatchObject({ model: "small", connectionId, purpose: "cli-session-summary", maxOutput: SUMMARY_MAX_OUTPUT });
        expect(SUMMARY_MAX_OUTPUT).toBeGreaterThanOrEqual(1500);
        peak = Math.max(peak, ++inFlight);
        await new Promise(resolve => setTimeout(resolve, 5));
        inFlight--;
        if (reply instanceof Error)
            throw reply;
        return reply;
    });
    let summaries = service();
    cleanups.push(async () => { await vi.advanceTimersByTimeAsync(10); await summaries.close(); store.close(); rmSync(dir, { recursive: true, force: true }); });
    function session(id, last = Date.now()) {
        store.insert("cli_agent_sessions", { key: id, native_id: id, title: id, device_id: "dev", engine: "codex", cwd: "/", config_dir: "/",
            state: "idle", last_activity_at: last, first_seen_at: last, updated_at: last });
    }
    function turn(id, n, ended = Date.now()) {
        const digest = { prompt: "提问" + n, plan: { done: ["计划"], doing: null }, reply: "回复", events: [{ label: "提交" }] };
        store.run("INSERT INTO cli_agent_turns VALUES(?,?,?,?,?,?,?)", id, String(n), ended - 10, ended, "end", store.encrypt(JSON.stringify(digest)), ended);
    }
    return { get store() { return store; }, get summaries() { return summaries; }, session, turn, selection, bot, requests,
        respond: (value) => { reply = value; }, peak: () => peak, invalid: () => { reply = '{"goal":"无效"}'; }, enable: () => summaries.saveSettings({ selection, version: 0 }),
        restart: async () => { await summaries.close(); store.close(); store = new CoreStore(dir, key, "fixture"); summaries = service(); } };
}
it("migrates version 78 retry history into backoff only and reopens without reapplying the migration", async () => {
    const f = fixture();
    f.session("s");
    const saved = f.store.encrypt(JSON.stringify(sample)), due = Date.now() + 1_200_000;
    f.store.transaction(() => {
        f.store.run("ALTER TABLE cli_agent_summaries DROP COLUMN parse_failures");
        f.store.run("ALTER TABLE cli_agent_summaries RENAME COLUMN transient_failures TO failures");
        f.store.run("DELETE FROM schema_migrations WHERE version=79");
        f.store.run(`INSERT INTO cli_agent_summaries(session_key,summary_json,covered_until,covered_turn_id,model,generated_at,failures,failed_batch,retry_at)
      VALUES('s',?,11,'1','small',12,2,'["2"]',?)`, saved, due);
    });
    for (let opening = 0; opening < 2; opening++) {
        await f.restart();
        expect(f.store.get("SELECT * FROM cli_agent_summaries WHERE session_key='s'")).toMatchObject({
            summary_json: saved, covered_until: 11, covered_turn_id: "1", parse_failures: 0, transient_failures: 2, failed_batch: '["2"]', retry_at: due,
        });
        expect(f.store.get("SELECT checksum FROM schema_migrations WHERE version=79")?.checksum).toBe(hash(cliSummaryFailureKindsSchema));
    }
});
it("requires the exact object and counts Unicode code points", () => {
    expect(parseSessionSummary(JSON.stringify({ ...sample, goal: "🙂".repeat(40) }))?.goal).toHaveLength(80);
    for (const value of [{ ...sample, goal: "🙂".repeat(41) }, { ...sample, done: [] }, { ...sample, done: Array(5).fill("好") },
        { ...sample, done: ["字".repeat(31)] }, { ...sample, extra: true }, { ...sample, now: null }])
        expect(parseSessionSummary(JSON.stringify(value))).toBeUndefined();
    expect(parseSessionSummary("prose " + JSON.stringify(sample))).toBeUndefined();
});
it("accepts one outer fence and keeps strict validation inside it", () => {
    const json = JSON.stringify(sample);
    for (const tag of ["json", ""]) {
        const wrapped = "  ```" + tag + "\r\n" + json + "\r\n```  ";
        expect(parseSessionSummary(wrapped)).toEqual(sample);
        expect(parseSessionSummary("说明 " + wrapped)).toBeUndefined();
        expect(parseSessionSummary(wrapped + " 说明")).toBeUndefined();
        expect(parseSessionSummary(wrapped.replace(json, JSON.stringify({ ...sample, extra: true })))).toBeUndefined();
        expect(parseSessionSummary(wrapped.replace(json, "```json\n" + json + "\n```"))).toBeUndefined();
    }
});
it("rejects stale settings and stops serving summaries when the model becomes unavailable", () => {
    const f = fixture();
    expect(f.enable().status).toBe(200);
    expect(f.enable().status).toBe(409);
    f.store.saveModelVisibility({ connectionId: f.selection.connectionId, models: [], version: 0 });
    expect(f.summaries.settings().available).toBe(false);
    expect(f.summaries.saveSettings({ selection: f.selection, version: 1 }).status).toBe(400);
    f.store.saveModelVisibility({ connectionId: f.selection.connectionId, models: ["small"], version: 1 });
    f.store.run("UPDATE model_connections SET enabled=0 WHERE id=?", f.selection.connectionId);
    expect(f.summaries.settings().available).toBe(false);
});
it("enqueues once when a turn closes, including a first report that is already closed", async () => {
    const f = fixture(), at = Date.now();
    f.session("s");
    f.enable();
    const queue = vi.fn(() => f.summaries.enqueue("s"));
    const open = { turnId: "one", startedAt: at - 100, endedAt: null, outcome: "open", prompt: "提问", reply: "",
        events: [], plan: { done: [], doing: null, total: 0, completed: 0 }, tools: [] };
    saveTurns(f.store, "s", [open], at, at, queue);
    expect(queue).not.toHaveBeenCalled();
    const closed = { ...open, outcome: "end", endedAt: at };
    saveTurns(f.store, "s", [closed], at, at, queue);
    saveTurns(f.store, "s", [closed], at, at, queue);
    expect(queue).toHaveBeenCalledTimes(1);
    saveTurns(f.store, "s", [{ ...closed, turnId: "two" }], at, at, queue);
    expect(queue).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(20);
    expect(f.requests[0].turns).toHaveLength(2);
});
it("uses the timeline settings snapshot when queuing missing summaries", () => {
    const f = fixture();
    f.enable();
    f.session("s");
    f.turn("s", 1);
    const snapshot = f.summaries.settings();
    const settings = vi.spyOn(f.summaries, "settings");
    f.summaries.detail("s", snapshot);
    expect(settings).not.toHaveBeenCalled();
});
it("coalesces ended turns, checkpoints ties across restart and keeps the last valid encrypted result", async () => {
    const f = fixture(), start = Date.now();
    f.enable();
    f.session("s");
    for (let i = 1; i <= 7; i++)
        f.turn("s", i, start);
    expect(f.summaries.detail("s")).toEqual({});
    expect(f.requests).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(20);
    const prior = f.store.get("SELECT * FROM cli_agent_summaries");
    expect(prior).toMatchObject({ covered_until: start, covered_turn_id: "5" });
    expect(String(prior.summary_json)).not.toContain(sample.goal);
    expect(f.requests[0].turns).toHaveLength(5);
    await f.restart();
    expect(f.summaries.detail("s").summary).toMatchObject(sample);
    f.turn("s", 8, start + 1);
    f.summaries.enqueue("s");
    await vi.advanceTimersByTimeAsync(599_970);
    expect(f.requests).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(30);
    expect(f.requests[1]).toMatchObject({ previous: sample });
    expect(f.requests[1].turns).toHaveLength(3);
    expect(f.store.get("SELECT covered_until FROM cli_agent_summaries")?.covered_until).toBe(start + 1);
    f.invalid();
    f.turn("s", 9);
    f.summaries.enqueue("s");
    await vi.advanceTimersByTimeAsync(600_020);
    expect(f.summaries.detail("s").summary).toMatchObject(sample);
    expect(f.store.get("SELECT covered_turn_id FROM cli_agent_summaries")?.covered_turn_id).toBe("8");
    f.summaries.saveSettings({ selection: null, version: 1 });
    expect(f.summaries.detail("s")).toEqual({});
    f.store.run("DELETE FROM cli_agent_sessions WHERE key='s'");
    expect(f.store.all("SELECT * FROM cli_agent_summaries")).toEqual([]);
});
it("backs off across restarts, skips only the failed batch, and preserves the previous summary", async () => {
    const f = fixture(), minute = 60_000;
    f.session("s");
    f.turn("s", 1);
    f.enable();
    await vi.advanceTimersByTimeAsync(20);
    const state = () => f.store.get("SELECT * FROM cli_agent_summaries WHERE session_key='s'");
    const saved = state().summary_json;
    f.invalid();
    f.turn("s", 2);
    f.summaries.enqueue("s");
    await vi.advanceTimersByTimeAsync(10 * minute);
    expect(state()).toMatchObject({ parse_failures: 1, transient_failures: 0, covered_turn_id: "1" });
    f.turn("s", 3);
    await f.restart();
    for (const [failures, delay] of [[1, 20], [2, 40]]) {
        const due = Number(state().retry_at);
        expect(due - Date.now()).toBeGreaterThan((delay - 1) * minute);
        expect(due - Date.now()).toBeLessThanOrEqual(delay * minute);
        f.summaries.detail("s");
        f.summaries.enqueue("s");
        await vi.advanceTimersByTimeAsync(due - Date.now() - 1);
        expect(f.requests).toHaveLength(failures + 1);
        expect(state().parse_failures).toBe(failures);
        await vi.advanceTimersByTimeAsync(10);
    }
    expect(state()).toMatchObject({ parse_failures: 0, transient_failures: 0, covered_turn_id: "2", summary_json: saved });
    expect(f.requests.slice(1).map(r => r.turns)).toEqual(Array(3).fill(f.requests[1].turns));
    f.respond(JSON.stringify(sample));
    await vi.advanceTimersByTimeAsync(10 * minute);
    expect(f.requests.at(-1)?.turns).toMatchObject([{ prompt: "提问3" }]);
    expect(state()).toMatchObject({ parse_failures: 0, transient_failures: 0, covered_turn_id: "3" });
});
it("retains the batch through a provider outage, caps backoff and resumes on recovery", async () => {
    const f = fixture(), minute = 60_000;
    const state = () => f.store.get("SELECT * FROM cli_agent_summaries WHERE session_key='s'");
    const wake = async () => { await vi.advanceTimersByTimeAsync(Number(state().retry_at) - Date.now() + 10); };
    f.session("s");
    f.turn("s", 1);
    f.invalid();
    f.enable();
    await vi.advanceTimersByTimeAsync(20);
    expect(state()).toMatchObject({ parse_failures: 1, transient_failures: 0 });
    f.turn("s", 2);
    f.respond(new Error("provider unavailable"));
    let attempts = 0;
    for (const delay of [20, 40, 80, 160, 320, 360, 360]) {
        await wake();
        attempts++;
        expect(state()).toMatchObject({ parse_failures: 1, transient_failures: attempts, covered_until: 0, covered_turn_id: "" });
        expect(Number(state().retry_at) - Date.now()).toBeGreaterThan(delay * minute - 20);
        expect(Number(state().retry_at) - Date.now()).toBeLessThanOrEqual(delay * minute);
        expect(f.requests.at(-1)?.turns).toMatchObject([{ prompt: "提问1" }]);
        if (attempts === 3)
            await f.restart();
        f.respond(new DOMException("timeout", "TimeoutError"));
    }
    f.invalid();
    await wake();
    expect(state()).toMatchObject({ parse_failures: 2, transient_failures: 0 });
    f.respond(new Error("connection lost"));
    await wake();
    expect(state()).toMatchObject({ parse_failures: 2, transient_failures: 1 });
    f.respond(JSON.stringify(sample));
    await wake();
    expect(state()).toMatchObject({ parse_failures: 0, transient_failures: 0, retry_at: 0, covered_turn_id: "1" });
    expect(f.summaries.detail("s").summary).toMatchObject(sample);
    await vi.advanceTimersByTimeAsync(10 * minute);
    expect(state().covered_turn_id).toBe("2");
});
it("defers an exhausted daily budget to Shanghai midnight without charging the batch a failure", async () => {
    const f = fixture();
    f.session("s");
    f.turn("s", 1);
    f.invalid();
    f.enable();
    await vi.advanceTimersByTimeAsync(20);
    f.respond(new Error("connection lost"));
    await vi.advanceTimersByTimeAsync(20 * 60_000 + 10);
    f.respond(new BudgetSpent());
    await vi.advanceTimersByTimeAsync(20 * 60_000 + 10);
    const midnight = Date.parse("2026-12-05T16:00:00Z");
    expect(f.store.get("SELECT parse_failures,transient_failures,retry_at,covered_turn_id FROM cli_agent_summaries"))
        .toEqual({ parse_failures: 1, transient_failures: 1, retry_at: midnight, covered_turn_id: "" });
    await f.restart();
    f.summaries.detail("s");
    f.summaries.enqueue("s");
    f.respond(JSON.stringify(sample));
    await vi.advanceTimersByTimeAsync(midnight - Date.now() - 1);
    expect(f.requests).toHaveLength(3);
    await vi.advanceTimersByTimeAsync(10);
    expect(f.summaries.detail("s").summary).toMatchObject(sample);
});
it("starts with the newest 20 active sessions, queues older sessions on demand and caps concurrency", async () => {
    const f = fixture();
    for (let i = 0; i < 22; i++) {
        f.session(String(i), Date.now() - i);
        f.turn(String(i), 1);
    }
    f.session("empty");
    f.session("old", Date.now() - 2 * DAY_MS);
    f.turn("old", 1);
    f.enable();
    await vi.advanceTimersByTimeAsync(200);
    expect(f.requests.map(r => r.title)).toEqual(Array.from({ length: 20 }, (_, i) => String(i)));
    expect(f.peak()).toBe(2);
    f.summaries.detail("old");
    f.summaries.detail("empty");
    await vi.advanceTimersByTimeAsync(20);
    expect(f.requests).toHaveLength(21);
    expect(f.summaries.detail("old").summary).toMatchObject(sample);
});
it("counts actuals and in-flight reservations across restarts independently of the memory allowance", async () => {
    const f = fixture();
    function receipt(id, n) {
        f.store.insert("assistant_usage", { id, bot_id: f.bot, purpose: "cli-session-summary", model: "small", status: "running", reserved_tokens: n, created_at: Date.now() });
    }
    receipt("a", 399_999);
    expect(() => checkSummaryBudget(f.store, 1)).not.toThrow();
    expect(() => checkSummaryBudget(f.store, 2)).toThrow(BudgetSpent);
    await f.restart();
    expect(() => checkSummaryBudget(f.store, 2)).toThrow(BudgetSpent);
    f.store.run("UPDATE assistant_usage SET input_tokens=1,output_tokens=1");
    for (let n = 1; n < 600; n++)
        receipt(String(n), 1);
    expect(() => checkSummaryBudget(f.store, 1)).toThrow(BudgetSpent);
    expect(memoryUsage(f.store, f.bot)).toBe(0);
    await vi.advanceTimersByTimeAsync(DAY_MS);
    expect(() => checkSummaryBudget(f.store, 1)).not.toThrow();
});
