import { describe, expect, it } from "vitest";
import { ConversationIndex } from "./conversation-index.ts";
import { OVERLAY_SEQ_STRIDE, SessionStreamDiff, allocateOverlaySeq, isOverlaySeq, overlayPage, persistedUnitOf, reconcileOverlayTurns, } from "./session-ledger.ts";
const persisted = (unit, kind, id, text, sub = 0, ts = 1000 + unit * 10) => kind === "tool"
    ? { id, ts, seq: (unit + 1) * OVERLAY_SEQ_STRIDE + sub, kind: "tool", name: text, input: "", status: "ok" }
    : { id, ts, seq: (unit + 1) * OVERLAY_SEQ_STRIDE + sub, kind, text };
function makeTurn(baseUnit, overrides = {}) {
    return {
        baseUnit,
        nextSlot: 0,
        startedAt: 10_000,
        stopping: false,
        completed: false,
        items: [],
        ...overrides,
    };
}
describe("session-ledger watermark overlay reconciliation", () => {
    it("settles an old completed turn that slid before the 40-item page without teleporting it to the bottom", () => {
        const turn0 = makeTurn(-1, { completed: true, endedAt: 1000 });
        turn0.items.push({ id: "live-0", ts: 1000, seq: allocateOverlaySeq(turn0), kind: "user", text: "第一条消息" });
        // Page only holds persisted steps 205..244 (hasOlderPersisted: true)
        const page = [
            persisted(205, "user", "agy:205", "后来的消息"),
            persisted(244, "assistant", "agy:244", "最新回复"),
        ];
        const { items, settled } = reconcileOverlayTurns(page, [turn0], {
            persistedWatermark: 244,
            hasOlderPersisted: true,
            now: 200_000,
        });
        expect(settled.has(turn0)).toBe(true);
        expect(items.map((item) => item.id)).toEqual(["agy:205", "agy:244"]);
    });
    it("settles an interrupted 84-step turn on a 40-item page without a 200-item lookback", () => {
        const interrupted = makeTurn(160, { stopping: true, completed: true, endedAt: 50_000 });
        interrupted.items.push({ id: "live-u", ts: 40_000, seq: allocateOverlaySeq(interrupted), kind: "user", text: "帮我重构" }, { id: "live-t", ts: 45_000, seq: allocateOverlaySeq(interrupted), kind: "tool", name: "edit_file", input: "a.ts", status: "running" }, { id: "live-abort", ts: 50_000, seq: allocateOverlaySeq(interrupted), kind: "turn", phase: "aborted" });
        // 84 steps persisted (161..244); the 40-item page only contains 205..244!
        const page = [];
        for (let step = 205; step <= 243; step += 1) {
            page.push(persisted(step, "tool", `agy:${step}`, "edit_file"));
        }
        page.push({ id: "agy:244:aborted", ts: 50_000, seq: (244 + 1) * OVERLAY_SEQ_STRIDE + 99, kind: "turn", phase: "aborted" });
        const { items, settled } = reconcileOverlayTurns(page, [interrupted], {
            persistedWatermark: 244,
            hasOlderPersisted: true,
            now: 55_000,
        });
        expect(settled.has(interrupted)).toBe(true);
        expect(items.map((item) => item.id)).toEqual(page.map((item) => item.id));
    });
    it("keeps an unpersisted error turn anchored strictly at its baseUnit overlay seq before later turns", () => {
        const failed = makeTurn(10, { completed: true, endedAt: 20_000, error: "network error" });
        failed.items.push({ id: "live-fail-u", ts: 19_000, seq: allocateOverlaySeq(failed), kind: "user", text: "失败的消息" }, { id: "live-fail-e", ts: 20_000, seq: allocateOverlaySeq(failed), kind: "notice", level: "error", text: "network error" });
        const page = [
            persisted(10, "assistant", "agy:10", "上一轮回复"),
            persisted(11, "user", "agy:11", "下一轮成功消息"),
            persisted(12, "assistant", "agy:12", "下一轮回复"),
        ];
        const { items, settled } = reconcileOverlayTurns(page, [failed], {
            persistedWatermark: 12,
            hasOlderPersisted: false,
            now: 30_000,
        });
        expect(settled.has(failed)).toBe(false);
        // Error turn stays strictly between step 10 (11000) and step 11 (12000), NEVER appended after step 12!
        expect(items.map((item) => item.id)).toEqual(["agy:10", "live-fail-u", "live-fail-e", "agy:11", "agy:12"]);
        expect(isOverlaySeq(items[1].seq)).toBe(true);
        expect(persistedUnitOf(items[0])).toBe(10);
        expect(persistedUnitOf(items[3])).toBe(11);
    });
    it("never collides when two turns send identical text because matching uses baseUnit watermarks only", () => {
        const first = makeTurn(1, { completed: true, endedAt: 10_000 });
        first.items.push({ id: "live-1", ts: 9_000, seq: allocateOverlaySeq(first), kind: "user", text: "继续" }, { id: "live-1a", ts: 10_000, seq: allocateOverlaySeq(first), kind: "assistant", text: "第一步完成" });
        const second = makeTurn(3, { completed: false });
        second.items.push({ id: "live-2", ts: 20_000, seq: allocateOverlaySeq(second, [first]), kind: "user", text: "继续" });
        // Persisted disk has turn 1 (steps 2..3), NOT turn 2 yet (watermark = 3)
        const page = [
            persisted(1, "assistant", "agy:1", "开场"),
            persisted(2, "user", "agy:2", "继续"),
            persisted(3, "assistant", "agy:3", "第一步完成"),
        ];
        const { items, settled } = reconcileOverlayTurns(page, [first, second], {
            persistedWatermark: 3,
            hasOlderPersisted: false,
            now: 21_000,
        });
        expect(settled.has(first)).toBe(true);
        expect(settled.has(second)).toBe(false);
        expect(items.map((item) => item.id)).toEqual(["agy:1", "agy:2", "agy:3", "live-2"]);
    });
});
describe("managed conversation paging", () => {
    it("crosses the actual overlay watermark, changes one revision, then replaces the full overlay in one delta", async () => {
        const disk = Array.from({ length: 25 }, (_, i) => persisted(i, "user", `old-${i}`, `old ${i}`));
        const live = makeTurn(24);
        const session = { tails: [live] };
        live.items.push({ kind: "user", id: "live-u", ts: 100, text: "task", seq: allocateOverlaySeq(live) });
        for (let n = 0; n < 420; n++) {
            live.items.push({ kind: "tool", id: `step-${n}`, ts: 101 + n, name: "Read", input: "x", status: "ok", seq: allocateOverlaySeq(live) });
        }
        live.items.push({ kind: "assistant", id: "live-a", ts: 600, text: "draft", seq: allocateOverlaySeq(live) });
        disk.push(persisted(25, "user", "saved-u", "task"));
        for (let i = 0; i < 1250; i++)
            disk.push(persisted(26 + i, "tool", `saved-${i}`, "Read"));
        let diskReads = 0;
        const read = async ({ before, limit }) => {
            diskReads++;
            const end = before ? disk.findIndex(item => item.id === before) : disk.length;
            return { items: end < 0 ? [] : disk.slice(Math.max(0, end - limit), end), more: end > limit };
        };
        const page = options => overlayPage(read, () => disk.length - 1, session, options);
        const index = new ConversationIndex({ page }, true);
        await index.load();
        const shown = index.snapshot();
        expect(shown.items.filter(item => item.turnInfo)).toHaveLength(20);
        expect(shown.items.slice(-3).map(item => item.id)).toEqual(["old-24", "live-u", "live-a"]);
        expect(shown.items.some(item => item.id === "saved-u")).toBe(false);
        const calls = diskReads;
        const oldRevision = shown.items.at(-2)?.turnInfo?.revision;
        Object.assign(live.items.at(-2), { output: "changed" });
        const delta = await index.refresh(await page({ limit: 40 }));
        expect(delta.items.map(item => item.id)).toEqual(["live-u"]);
        expect(delta.items[0].turnInfo?.revision).not.toBe(oldRevision);
        expect(delta.removeIds).toBeUndefined();
        expect((await index.read({ view: "detail", turnId: "live-u", limit: 1 })).items[0]).toMatchObject({ id: "step-419", output: "changed" });
        expect(diskReads).toBe(calls);
        live.completed = true;
        disk.push(persisted(1276, "assistant", "saved-a", "done"));
        const settled = await index.refresh(await page({ limit: 40 }));
        expect(settled.removeIds).toEqual(["live-u", "live-a"]);
        expect(settled.items.map(item => item.id)).toEqual(["saved-u", "saved-a"]);
        const log = await index.read({ view: "detail", turnId: "saved-u", before: "saved-1" });
        expect(log.items.map(item => item.id)).toEqual(["saved-0"]);
        expect(log.more).toBe(false);
        expect(await index.read({ view: "detail", turnId: "saved-u", before: "step-419" })).toEqual({ items: [], more: false });
        disk.push(persisted(1277, "user", "next", "another turn"));
        expect((await index.refresh(await page({ limit: 40 }))).removeIds).toBeUndefined();
        index.close();
    });
});
describe("SessionStreamDiff", () => {
    it("converges live overlay items to persisted items via atomic { epoch, removeIds, items } without reset", () => {
        const diff = new SessionStreamDiff({ hasOverlays: true });
        const base = [persisted(1, "user", "agy:1", "hi"), persisted(2, "assistant", "agy:2", "hello")];
        const init = diff.advance(base, false);
        expect(init).toMatchObject({ epoch: 1, reset: true, items: base });
        const liveU = { id: "live-u", ts: 2000, seq: 3500, kind: "user", text: "run" };
        const liveA = { id: "live-a", ts: 2100, seq: 3501, kind: "assistant", text: "working..." };
        const delta1 = diff.advance([...base, liveU, liveA], false);
        expect(delta1).toEqual({ epoch: 1, items: [liveU, liveA] });
        // Persisted steps 3 & 4 replace live-u & live-a atomically at the SAME epoch
        const p3 = persisted(3, "user", "agy:3", "run");
        const p4 = persisted(4, "assistant", "agy:4", "done");
        const delta2 = diff.advance([...base, p3, p4], false);
        expect(delta2).toEqual({ epoch: 1, removeIds: ["live-u", "live-a"], items: [p3, p4] });
        expect(delta2?.reset).toBeUndefined();
        expect(diff.currentEpoch).toBe(1);
    });
    it("does not drop a live user item when an active turn exceeds the 40-item page window", () => {
        const diff = new SessionStreamDiff({ hasOverlays: true });
        const base = [persisted(1, "assistant", "agy:1", "ready")];
        diff.advance(base, false);
        // Build a 45-item active overlay turn (baseUnit = 1 -> seq 2500..2544)
        const liveItems = [];
        for (let i = 0; i < 45; i += 1) {
            liveItems.push(i === 0
                ? { id: "live-user", ts: 5000, seq: 2500, kind: "user", text: "big task" }
                : { id: `live-step-${i}`, ts: 5000 + i, seq: 2500 + i, kind: "tool", name: "read_file", input: `${i}.ts`, status: "ok" });
        }
        const first40 = diff.advance([base[0], ...liveItems.slice(0, 39)], false);
        expect(first40?.removeIds).toBeUndefined();
        // Window slides to liveItems[5..44] (40 items); live-user (seq 2500) slid off the left,
        // while maxPersistedSeq is still 2000 (< 2500), so live-user MUST NOT be removed!
        const slid = diff.advance(liveItems.slice(5), true);
        expect(slid?.reset).toBeUndefined();
        expect(slid?.removeIds).toBeUndefined();
        expect(slid?.items.map((item) => item.id)).toEqual(liveItems.slice(39).map((item) => item.id));
    });
    it("never drops older persisted Codex App items with seq % 1000 >= 500 when window slides past 40 items", () => {
        const diff = new SessionStreamDiff({ hasOverlays: false });
        const turnItems = [];
        for (let turn = 0; turn < 25; turn += 1) {
            const baseSeq = (turn + 1) * 1_000_000;
            turnItems.push({ id: `u-${turn}`, ts: 1000 + turn, seq: baseSeq + 1, kind: "user", text: `q${turn}` });
            turnItems.push({ id: `end-${turn}`, ts: 1000 + turn, seq: baseSeq + 999_999, kind: "turn", phase: "ended" });
        }
        // Initial 40-item window: items 0..39
        diff.advance(turnItems.slice(0, 40), false);
        // Window slides to items 10..49; items 0..9 (including end-0..end-4 whose seq % 1000 === 999) slid left
        const slid = diff.advance(turnItems.slice(10, 50), true);
        expect(slid?.reset).toBeUndefined();
        expect(slid?.removeIds).toBeUndefined();
        expect(slid?.items.map((item) => item.id)).toEqual(turnItems.slice(40, 50).map((item) => item.id));
    });
    it("keeps only the database watermark across reconnect and detects a rewind while closed", () => {
        const original = new SessionStreamDiff({ initialEpoch: 5, hasOverlays: true });
        const rows = [persisted(1, "user", "q", "prompt"), persisted(2, "assistant", "a", "answer")];
        original.advance(rows, false);
        const resume = () => new SessionStreamDiff({ initialEpoch: original.currentEpoch, checkpoint: original.checkpoint, hasOverlays: true });
        expect(resume().advance(rows, false)).toMatchObject({ epoch: 5, reset: true });
        expect(resume().advance(rows.slice(0, 1), false)).toMatchObject({ epoch: 6, reset: true });
    });
    it("increments epoch and emits reset: true only on genuine persisted truncation/rewind", () => {
        const diff = new SessionStreamDiff({ hasOverlays: true });
        const full = [persisted(1, "user", "agy:1", "a"), persisted(2, "assistant", "agy:2", "b"), persisted(3, "user", "agy:3", "c")];
        diff.advance(full, false);
        expect(diff.currentEpoch).toBe(1);
        const rewound = diff.advance(full.slice(0, 1), false);
        expect(rewound).toEqual({ epoch: 2, reset: true, items: full.slice(0, 1) });
        expect(diff.currentEpoch).toBe(2);
    });
});
