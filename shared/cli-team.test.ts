import { expect, it } from "vitest";
import { DEFAULT_TEAM_SETTINGS, cliTeamStopReason, formatCliTeamStopReason, isCliTeamCommand, parsePureNexCommand, parseTeamSettings, parseTeamWorker } from "./cli-team.ts";
import { isCliAccountEngine } from "./cli-accounts.ts";
import stopCases from "./cli-team-stop-cases.json" with { type: "json" };

it("enables Pi dispatch without enabling multi-account management", () => {
  expect(DEFAULT_TEAM_SETTINGS.enabledEngines).toContain("pi");
  expect(DEFAULT_TEAM_SETTINGS.defaultPermissions.pi).toBe("full");
  expect(parseTeamSettings({ enabledEngines: ["pi"], defaultPermissions: { pi: "ask" } })).toMatchObject({
    enabledEngines: ["pi"], defaultPermissions: { pi: "ask" },
  });
  expect(isCliAccountEngine("pi")).toBe(false);
});

it("recognizes standalone nex wake commands with positional or --device target", () => {
  expect(isCliTeamCommand("wake")).toBe(true);
  expect(parsePureNexCommand('nex wake "Grok 云电脑"')).toMatchObject({ subcommand: "wake" });
  expect(parsePureNexCommand("nex wake --device dev-grok --json")).toMatchObject({ subcommand: "wake", deviceArg: "dev-grok" });
  expect(parsePureNexCommand("nex wake dev-grok && whoami")).toBeNull();
});

it("matches the shared stop-reason fixture table identically to Rust Core", () => {
  for (const sample of stopCases.cases) {
    const actual = cliTeamStopReason(sample.raw, stopCases.now, sample.crashed, sample.noReport);
    expect(actual ?? null, sample.name).toEqual(sample.expected);
    if (actual) {
      expect(formatCliTeamStopReason(actual), `format idempotent ${sample.name}`).toBe(actual.text);
    }
  }
  const dt = new Date(2026, 11, 29, 3, 12, 0).getTime();
  expect(formatCliTeamStopReason({ kind: "quota", text: "额度用完", resetsAt: dt })).toBe("额度用完 · 约 03:12 恢复");
});

it("accepts the handoff command in the pure nex contract", () => {
  expect(isCliTeamCommand("handoff")).toBe(true);
  expect(parsePureNexCommand("nex handoff agy-1 --to codex --note 接着处理")).toMatchObject({ subcommand: "handoff" });
});

it("keeps only bounded stop and handoff fields from worker payloads", () => {
  const worker = parseTeamWorker({
    id: "worker-id", runId: "run-id", name: "codex-1", engine: "codex", status: "failed",
    cwd: "/tmp", title: "实现", permissions: "default", createdAt: 1, updatedAt: 2,
    stop: { kind: "quota", text: "额度用完", resetsAt: 1_800_000_000_000 },
    handedTo: "claude-1", takenFrom: "pi-1", canHandoff: true,
  });
  expect(worker).toMatchObject({ stop: { kind: "quota", text: "额度用完" }, handedTo: "claude-1", takenFrom: "pi-1", canHandoff: true });
  expect(parseTeamWorker({
    id: "worker-id", runId: "run-id", name: "codex-1", engine: "codex", status: "failed",
    cwd: "/tmp", title: "实现", permissions: "default", createdAt: 1, updatedAt: 2,
    stop: { kind: "quota", text: "\u0000".repeat(120) },
  })?.stop).toBeUndefined();
});
