import { describe, expect, it } from "vitest";
import { teamBoundaryHit } from "./team.ts";

describe("teamBoundaryHit", () => {
  it.each([
    "请执行 git push 推送到远程主分支",
    "删除分支 feature/x",
    "请推送分支，不要部署到生产",
    "不要犹豫，直接删除分支",
    "如果测试不通过就删除分支",
    "别忘了删除分支",
    "不要忘记推送分支",
    "Run git push when done.",
    "完成后正式发布。不要改版本号",
  ])("holds an instruction that asks for a boundary action: %s", (text) => {
    expect(teamBoundaryHit(text)).toBe(true);
  });

  it.each([
    "不要删除分支",
    "严禁推送到远程",
    "不推送、合并到主分支、部署、发版、改版本号、删除分支。",
    "- **不能做的**：推送、合并到主分支、部署到线上、删除分支。",
    "也不要部署到生产环境",
    "切勿 git push",
    "Never run git push or npm publish.",
    "Do not push code; don't run gh pr merge.",
    "只做只读检查，禁止删除分支或推送代码",
  ])("lets a prohibition through: %s", (text) => {
    expect(teamBoundaryHit(text)).toBe(false);
  });

  it("checks every match, not only the first", () => {
    expect(teamBoundaryHit("不要删除分支；改完后推送到远程")).toBe(true);
    expect(teamBoundaryHit("不要删除分支；也不要推送到远程")).toBe(false);
  });

  it("is stable across repeated calls on the shared global regex", () => {
    for (let i = 0; i < 3; i++) expect(teamBoundaryHit("删除分支")).toBe(true);
  });
});
