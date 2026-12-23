import { DatabaseSync } from "node:sqlite";
import { describe, expect, it } from "vitest";
import { planCoverage, planStep, runningPlan, validatePlanProposal, validatePlanUpdate } from "./task-plans.ts";
const steps = (...rows) => rows.map(([text, done]) => ({ text, done }));
/** Just the tool_calls columns the plan helpers read, in memory. */
function calls() {
    const db = new DatabaseSync(":memory:");
    db.exec("CREATE TABLE tool_calls (id TEXT PRIMARY KEY, task_id TEXT, tool_name TEXT, status TEXT, arguments_json TEXT, created_at INTEGER)");
    let clock = 1000;
    const add = (taskId, toolName, status, args, at = ++clock) => {
        const callId = `${toolName}-${at}`;
        db.prepare("INSERT INTO tool_calls VALUES (?,?,?,?,?,?)").run(callId, taskId, toolName, status, JSON.stringify(args), at);
        return callId;
    };
    const set = (callId, status) => { db.prepare("UPDATE tool_calls SET status=? WHERE id=?").run(status, callId); };
    const store = { get: (sql, ...args) => db.prepare(sql).get(...args) };
    return { add, set, store };
}
const proposal = { title: "清理旧密钥", steps: steps(["列出旧密钥", false], ["删除旧密钥", false]) };
const standard = { approvalRequired: true, secretOriginMismatch: false };
describe("plan tool arguments", () => {
    it("accepts a whole plan of 2–8 unfinished steps", () => {
        expect(() => validatePlanProposal({ title: "把评审会改到周一", steps: steps(["查日历", false], ["改日程\n周五 15:00 → 周一 10:00", false]), note: "批准前不会改动日历" })).not.toThrow();
        expect(() => validatePlanProposal({ title: "一步", steps: steps(["查日历", false]) })).toThrow("2–8");
        expect(() => validatePlanProposal({ title: "已经做了", steps: steps(["查日历", true], ["改日程", false]) })).toThrow("done");
        expect(() => validatePlanProposal({ title: "", steps: steps(["a", false], ["b", false]) })).toThrow();
    });
    it("reads a step's second line as its key parameters", () => {
        expect(planStep("修改日程\n12月18日 → 12月21日")).toEqual({ title: "修改日程", detail: "12月18日 → 12月21日" });
        expect(planStep("  查日历  ")).toEqual({ title: "查日历" });
    });
    it("needs every step back with its done flag in an update", () => {
        expect(() => validatePlanUpdate({ steps: steps(["查日历", true], ["改日程", false]), note: "4 人都有空" })).not.toThrow();
        expect(() => validatePlanUpdate({ steps: [{ text: "查日历" }, { text: "改日程", done: false }] })).toThrow("done");
        expect(() => validatePlanUpdate({ steps: steps(["a", true], ["b", true]), summary: "x".repeat(161) })).toThrow();
    });
});
describe("an approved plan covers its steps", () => {
    it("is running only after approval, until an update finishes it", () => {
        const { add, set, store } = calls();
        expect(runningPlan(store, "t1")).toBeUndefined();
        const approved = add("t1", "plan.propose", "awaiting_approval", proposal);
        expect(runningPlan(store, "t1")).toBeUndefined();
        set(approved, "succeeded");
        expect(runningPlan(store, "t1")).toBe(approved);
        add("t1", "plan.update", "succeeded", { steps: steps(["列出旧密钥", true], ["删除旧密钥", false]), note: "找到 2 条" });
        expect(runningPlan(store, "t1")).toBe(approved);
        expect(runningPlan(store, "t2")).toBeUndefined();
        // A failed update does not finish the plan; a successful one with every step done does.
        add("t1", "plan.update", "failed", { steps: steps(["列出旧密钥", true], ["删除旧密钥", true]) });
        expect(runningPlan(store, "t1")).toBe(approved);
        add("t1", "plan.update", "succeeded", { steps: steps(["列出旧密钥", true], ["删除旧密钥", true]) });
        expect(runningPlan(store, "t1")).toBeUndefined();
    });
    it("ends with a summary, and a newer proposal replaces the plan until it is approved", () => {
        const { add, store } = calls();
        add("t1", "plan.propose", "succeeded", proposal);
        add("t1", "plan.update", "succeeded", { steps: steps(["列出旧密钥", true], ["删除旧密钥", false]), summary: "只剩 1 条，留给用户决定" });
        expect(runningPlan(store, "t1")).toBeUndefined();
        const second = add("t1", "plan.propose", "succeeded", proposal);
        expect(runningPlan(store, "t1")).toBe(second);
        add("t1", "plan.propose", "rejected", proposal);
        expect(runningPlan(store, "t1")).toBeUndefined();
        add("t1", "plan.propose", "awaiting_approval", proposal);
        expect(runningPlan(store, "t1")).toBeUndefined();
    });
    it("covers only the standard-mode deletions, never a secret sent to an unregistered site", () => {
        const { add, store } = calls();
        const plan = add("t1", "plan.propose", "succeeded", proposal);
        expect(planCoverage(store, "t1", "secret.delete", standard)).toBe(plan);
        expect(planCoverage(store, "t1", "skill.delete", standard)).toBe(plan);
        // Nothing to cover when no approval is needed (full mode), and no other action is covered.
        expect(planCoverage(store, "t1", "secret.delete", { approvalRequired: false, secretOriginMismatch: false })).toBeUndefined();
        expect(planCoverage(store, "t1", "web.fetch", { approvalRequired: true, secretOriginMismatch: true })).toBeUndefined();
        expect(planCoverage(store, "t1", "plan.propose", standard)).toBeUndefined();
        expect(planCoverage(store, "t2", "secret.delete", standard)).toBeUndefined();
    });
});
