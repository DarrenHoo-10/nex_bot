import { describe, expect, it } from "vitest";
import { SUMMARY_MAX, TURN_PREVIEW_MAX, parseCliItems } from "../../shared/cli-agents.ts";
import { conversationPage, projectConversation } from "./cli-conversation.ts";
const user = (i) => ({ kind: "user", id: `u${i}`, text: `prompt ${i}`, ts: i, seq: i });
const action = (i) => ({ kind: "tool", id: `t${i}`, name: "Bash", input: "internal command", output: `private output ${i}`, status: "ok", ts: i, seq: i });
const answer = (i) => ({ kind: "assistant", id: `a${i}`, text: `answer ${i}`, ts: i, seq: i });
describe("each turn carries its own plan", () => {
    const todo = (i, rows) => ({ kind: "tool", id: `todo${i}`, name: "TodoWrite",
        input: JSON.stringify({ todos: rows.map(([content, status]) => ({ content, status })) }), output: "ok", status: "ok", ts: i, seq: i });
    it("keeps the task list, sub-agents and background jobs, finished ones included", () => {
        const raw = [
            user(1), todo(2, [["读取样式", "completed"], ["改颜色", "in_progress"], ["跑检查", "pending"]]),
            { kind: "tool", id: "agent", name: "Task", input: JSON.stringify({ description: "检查对比度" }), output: "done", status: "ok", ts: 3, seq: 3 },
            { kind: "tool", id: "job", name: "Bash", input: JSON.stringify({ command: "corepack pnpm exec vite --port 5173", run_in_background: true }),
                output: "Command running in background with ID: bash_1", status: "ok", ts: 4, seq: 4 },
            answer(5), user(6), answer(7),
        ];
        const turns = projectConversation(raw, true);
        expect(parseCliItems(turns[0].items)?.[0]?.turnInfo?.plan).toEqual({
            steps: [{ title: "读取样式", state: "done" }, { title: "改颜色", state: "running" }, { title: "跑检查", state: "todo" }],
            agents: [{ title: "检查对比度", state: "done" }],
            jobs: [{ title: "Vite 开发服务器", state: "running" }],
        });
        expect(turns[1].items[0].turnInfo?.plan).toBeUndefined();
    });
    it("drops a malformed plan without losing the item that carries it", () => {
        const [turn] = projectConversation([user(1), answer(2)], false);
        const first = { ...turn.items[0], turnInfo: { ...turn.items[0].turnInfo, plan: { steps: [{ title: "", state: "done" }], agents: [], jobs: [] } } };
        const parsed = parseCliItems([first, ...turn.items.slice(1)]);
        expect(parsed?.[0]?.id).toBe("u1");
        expect(parsed?.[0]?.turnInfo).not.toHaveProperty("plan");
    });
});
describe("conversation and execution are separate feeds", () => {
    it("distinguishes a delayed idle snapshot from a native end even without a reply", () => {
        const raw = [{ kind: "turn", id: "start", phase: "started", ts: 1 }, user(2), action(3)];
        const project = (active) => parseCliItems(projectConversation(raw, active)[0].items)?.[0]?.turnInfo;
        expect(project(false)).toMatchObject({ state: "ended", nativeComplete: false, hasDetails: true });
        expect(project(true)).toMatchObject({ state: "running", nativeComplete: false });
        raw.push({ kind: "turn", id: "end", phase: "ended", ts: 3 });
        expect(project(false)).toMatchObject({ state: "ended", nativeComplete: true, hasDetails: true });
        expect(project(true)).toMatchObject({ state: "ended", nativeComplete: true });
        expect(projectConversation([user(1)], false)[0].items[0].turnInfo?.nativeComplete).toBeUndefined();
    });
    it("keeps a confirmed compaction beside the final response without the command or its instructions", () => {
        const turns = projectConversation([user(1), answer(2), { kind: "user", id: "cmd", text: "/compact 保留设计", ts: 3 },
            { kind: "notice", id: "n", level: "info", text: "上下文已压缩 · 527K → 38K", ts: 4 }], false);
        expect(turns).toHaveLength(1);
        expect(turns[0].items.map(i => i.id)).toEqual(["u1", "a2", "n"]);
        expect(turns[0].details).toEqual([]);
    });
    it("returns 20 complete turns even if the last one is thousands of steps long", () => {
        const raw = Array.from({ length: 20 }, (_, i) => [user(i * 2 + 1), answer(i * 2 + 2)]).flat();
        const turns = projectConversation([...raw, user(41), ...Array.from({ length: 1200 }, (_, i) => action(i + 42)), answer(1242)], false);
        const body = conversationPage(turns, { view: "conversation" });
        expect(body.items).toHaveLength(40);
        expect(body.more).toBe(true);
        expect(body.items.slice(-2).map(i => i.id)).toEqual(["u41", "a1242"]);
        expect(JSON.stringify(body)).not.toContain("private output");
        expect(parseCliItems(body.items)).toEqual(body.items);
        const prior = conversationPage(turns, { view: "conversation", before: body.items[0].turnId });
        expect(prior.items.map(i => i.id)).toEqual(["u1", "a2"]);
        expect(prior.more).toBe(false);
        const details = conversationPage(turns, { view: "detail", turnId: "u41" });
        expect(details.items).toHaveLength(50);
        expect(details.items.at(-1)?.id).toBe("t1241");
        expect(details.more).toBe(true);
        expect(conversationPage(turns, { view: "detail", turnId: "u41", before: details.items[0].id }).items.at(-1)?.id).toBe("t1191");
        expect(conversationPage(turns, { view: "detail", turnId: "u1" }).items).toEqual([]);
        expect(conversationPage(turns, { view: "detail", turnId: "missing" }).items).toEqual([]);
    });
    it("retains the last visible progress before steering, without repeating it below the guide", () => {
        const raw = [
            { kind: "turn", id: "first", phase: "started", ts: 1 }, user(2),
            { kind: "assistant", id: "old", ts: 3, text: "checking", replyPhase: "commentary" },
            { kind: "assistant", id: "new", ts: 4, text: "found the cause", replyPhase: "commentary" },
            user(5), { kind: "thinking", id: "thought", text: "internal text", ts: 6 },
            { kind: "tool", id: "op", name: "Bash", input: "not public", status: "running", ts: 7 },
        ];
        const [open] = projectConversation(raw, true);
        // while it runs, every worded segment streams, thinking included; tool inputs never do
        expect(open.items.map(i => i.id)).toEqual(["u2", "old", "new", "u5", "thought"]);
        expect(open.items[2]).toMatchObject({ kind: "assistant", text: "found the cause" });
        expect(open.items[2]).not.toHaveProperty("replyPhase");
        expect(open.items[4]).toMatchObject({ kind: "assistant", text: "internal text", turnId: "first" });
        expect(open.items[0].turnInfo).toMatchObject({ state: "running", activity: "正在执行命令", hasDetails: true });
        expect(open.items[0].turnInfo?.preview).toBeUndefined();
        expect(JSON.stringify(open.items)).not.toMatch(/not public/);
        const [quiet] = projectConversation(raw, true, { streamThinking: false });
        expect(quiet.items.map(i => i.id)).toEqual(["u2", "old", "new", "u5"]);
        expect(quiet.details.map(i => i.id)).toContain("thought");
        const final = { kind: "assistant", id: "final", text: "ready", ts: 8, replyPhase: "final" };
        const [streaming] = projectConversation([...raw, final], true);
        expect(streaming.items.at(-1)).toEqual({ ...final, turnId: "first" });
        expect(streaming.items[0].turnInfo?.preview).toBeUndefined();
        const [closed] = projectConversation([...raw, final, { kind: "turn", id: "end", phase: "ended", ts: 9 }], false);
        expect(closed.items.map(i => i.id)).toEqual(["u2", "new", "u5", "final"]);
        expect(closed.items[0].turnInfo).toMatchObject({ state: "ended", startedAt: 1, endedAt: 9 });
        expect(closed.details.map(i => i.id)).toEqual(["old", "new", "thought", "op"]);
    });
    it("keeps each streamed segment before its queued user prompt on replay", () => {
        const guide = { kind: "user", id: "guide", text: "引用「一段」\n注释：调整", ts: 2, queued: true, queuedByUser: true };
        const raw = [user(1), answer(3), guide, answer(4)];
        for (const active of [true, false]) {
            const [turn] = projectConversation(raw, active);
            expect(turn.items.map(item => item.id)).toEqual(["u1", "a3", "guide", "a4"]);
            expect(turn.items[0].turnInfo?.preview).toBeUndefined();
            expect(parseCliItems(turn.items)).toEqual(turn.items);
        }
    });
    it("promotes the same tentative ID, or demotes it when another step follows", () => {
        const raw = [user(1), answer(2)];
        const [running] = projectConversation(raw, true);
        expect(running.items[0].turnInfo?.provisionalId).toBe("a2");
        const [closed] = projectConversation(raw, false);
        expect(closed.items.at(-1)).toMatchObject({ id: "a2", replyPhase: "final" });
        expect(closed.items[0].turnInfo?.provisionalId).toBeUndefined();
        const [continued] = projectConversation([...raw, action(3)], true);
        expect(continued.items.map(i => i.id)).toEqual(["u1"]);
        expect(continued.items[0].turnInfo?.preview).toBe("answer 2");
        expect(continued.details.map(i => i.id)).toEqual(["a2", "t3"]);
        const [changed] = projectConversation([...raw, { ...action(3), ts: 4 }], true);
        expect(changed.items[0].turnInfo?.revision).not.toBe(continued.items[0].turnInfo?.revision);
    });
    it("keeps a named file link resolvable without sending the list of all files read", () => {
        const [turn] = projectConversation([user(1),
            { kind: "tool", id: "read", name: "Read", input: "config/extra.json", ts: 2, status: "ok" },
            { kind: "tool", id: "edit", name: "Edit", input: "app/src/auth.ts", ts: 3, status: "ok" },
            { kind: "assistant", id: "answer", text: "改动见 `auth.ts`。", replyPhase: "final", ts: 4 },
        ], false);
        expect(turn.items[0].turnInfo?.files).toEqual(["app/src/auth.ts"]);
        expect(JSON.stringify(turn.items)).not.toContain("extra.json");
    });
    it("retains deliverables without the write log and never promotes an interrupted comment", () => {
        const raw = [user(1),
            { kind: "tool", id: "write", name: "apply_patch", input: "docs/preview.html", ts: 2, status: "ok" },
            { kind: "assistant", id: "image", replyPhase: "artifact", text: "![image](result.png)", ts: 3 },
            answer(4), { kind: "user", id: "stop", text: "[Request interrupted by user]", ts: 5 },
        ];
        const [interrupted, failed] = projectConversation([...raw, user(6), { kind: "notice", id: "error", level: "error", text: "failed", ts: 7 }], false);
        expect(interrupted.items[0].turnInfo).toMatchObject({ state: "aborted", pages: ["docs/preview.html"] });
        expect(interrupted.items.map(i => i.id)).toEqual(["u1", "image", "stop"]);
        expect(interrupted.items.at(-1)).toMatchObject({ kind: "notice", text: "已中断" });
        expect(failed.items[0].turnInfo?.state).toBe("failed");
        expect(failed.items.at(-1)?.kind).toBe("notice");
    });
    it("preserves long live commentary beyond SUMMARY_MAX up to TURN_PREVIEW_MAX", () => {
        const longCommentary = "过程结论 ".repeat(400).trim();
        expect(Buffer.byteLength(longCommentary)).toBeGreaterThan(SUMMARY_MAX);
        expect(Buffer.byteLength(longCommentary)).toBeLessThan(TURN_PREVIEW_MAX);
        const raw = [
            { kind: "turn", id: "t1", phase: "started", ts: 1 },
            user(2),
            { kind: "assistant", id: "c1", ts: 3, text: longCommentary, replyPhase: "commentary" },
            { kind: "tool", id: "op", name: "Bash", input: "test", status: "running", ts: 4 },
        ];
        const [running] = projectConversation(raw, true);
        expect(running.items[0].turnInfo?.preview).toBe(longCommentary);
        expect(parseCliItems(running.items)).toEqual(running.items);
    });
    it("moves recovered mid-turn errors into details and keeps at most one unrecovered error per segment", () => {
        const err = (id, ts, text = "HTTP 529: overloaded") => ({ kind: "notice", id, level: "error", text, ts, seq: ts });
        const [recovered] = projectConversation([user(1), err("e1", 2), err("e2", 3), action(4), answer(5)], false);
        expect(recovered.items.map(i => i.id)).toEqual(["u1", "a5"]);
        expect(recovered.items[0].turnInfo).toMatchObject({ state: "ended", hasDetails: true });
        expect(recovered.details.map(i => i.id)).toEqual(["e1", "e2", "t4"]);
        const [failed] = projectConversation([user(1), err("e1", 2), action(3), err("e2", 4), err("e3", 5, "Connection error.")], false);
        expect(failed.items.map(i => i.id)).toEqual(["u1", "e3"]);
        expect(failed.items[0].turnInfo).toMatchObject({ state: "failed", hasDetails: true });
        expect(failed.details.map(i => i.id)).toEqual(["e1", "t3", "e2"]);
    });
});
