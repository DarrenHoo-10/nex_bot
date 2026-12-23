import { describe, expect, it } from "vitest";
import { isDispatchConfigEmpty, parseDispatchDefaults, resolveDispatchCandidates, resolveDispatchConfig, validateDispatchTeam } from "./cli-dispatch.ts";

describe("Bot dispatch rosters", () => {
  const role = { role: " 审查 ", engine: "codex", model: " gpt-5 ", effort: " high " };

  it("keeps legacy targets and resolves target and team overrides independently", () => {
    const defaults = parseDispatchDefaults({
      global: { deviceId: "d", engine: "claude", team: [role] },
      bots: { target: { engine: "agy" }, roster: { team: [{ role: "实现", engine: "agy" }] } },
    });
    expect(isDispatchConfigEmpty(defaults.bots.roster)).toBe(false);
    expect(resolveDispatchCandidates(defaults, "roster")[0]).toMatchObject({ engine: "claude", deviceId: "d" });
    expect(resolveDispatchConfig(defaults, "roster").team).toEqual([{ role: "实现", engine: "agy", model: "", effort: "" }]);
    expect(resolveDispatchConfig(defaults, "target").team).toEqual([{ role: "审查", engine: "codex", model: "gpt-5", effort: "high" }]);
    expect(resolveDispatchCandidates(defaults, "target")[0].engine).toBe("agy");
    expect(parseDispatchDefaults({ global: { engine: "codex" } }).global.team).toBeUndefined();
  });

  it("validates the whole team, including trimmed names and engine-specific effort", () => {
    const six = Array.from({ length: 6 }, (_, i) => ({ ...role, role: String(i) }));
    expect(validateDispatchTeam(six)).toHaveLength(6);
    expect(validateDispatchTeam([{ ...role, role: "🐹".repeat(12) }])).toHaveLength(1);
    for (const bad of [true, [...six, role], [role, { ...role, role: "审查" }], [null],
      ...[{ role: " " }, { role: "a\nb" }, { role: "长".repeat(13) }, { engine: "zcode" },
        { model: "not a model" }, { effort: "ultra", engine: "agy" }].map(value => [{ ...role, ...value }])]) {
      expect(() => validateDispatchTeam(bad)).toThrow();
    }
  });
});
