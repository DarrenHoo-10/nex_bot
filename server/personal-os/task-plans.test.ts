import { describe, expect, it } from "vitest";
import { planStep, validatePlanProposal, validatePlanUpdate } from "./task-plans.ts";

const steps = (...rows: [string, boolean][]) => rows.map(([text, done]) => ({ text, done }));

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
