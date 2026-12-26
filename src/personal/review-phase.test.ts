import { describe, expect, it } from "vitest";
import { openIssues, reviewState } from "./review-phase";

const issues = [{ severity: "high", issue: "真实地址可被伪造" }, { severity: "low", issue: "少一条单测" }];

describe("review gate wording", () => {
  it("reads the same phase from both sides", () => {
    const gate = { reviewRound: 2, reviewRounds: 3, reviewIssues: issues };
    expect(reviewState({ ...gate, role: "实现", phase: "reviewing" })?.label).toBe("等审查结果");
    expect(reviewState({ ...gate, role: "审查", phase: "reviewing" })?.label).toBe("审查中 2/3");
    expect(reviewState({ ...gate, role: "实现", phase: "fixing" })?.label).toBe("第 2 次修改");
    expect(reviewState({ ...gate, role: "审查", phase: "fixing" })?.label).toBe("2 个问题");
  });
  it("says a review that never happened differs from one that failed", () => {
    expect(reviewState({ role: "审查", phase: "needs_decision", reviewIssues: [] })?.label).toBe("没审成");
    expect(reviewState({ role: "审查", phase: "needs_decision", reviewIssues: issues })?.label).toBe("2 个问题");
  });
  it("leaves workers without a gate alone, and lists issues only while they are open", () => {
    expect(reviewState({ role: "审查" })).toBeUndefined();
    expect(openIssues({ role: "审查", phase: "fixing", reviewIssues: issues })).toHaveLength(2);
    expect(openIssues({ role: "审查", phase: "reviewing", reviewIssues: issues })).toHaveLength(0);
    expect(openIssues({ role: "实现", phase: "fixing", reviewIssues: issues })).toHaveLength(0);
  });
});
