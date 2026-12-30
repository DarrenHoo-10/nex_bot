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
    if (actual && actual.kind !== "quota") {
      expect(formatCliTeamStopReason(actual, stopCases.now), `format non-quota ${sample.name}`).toBe(actual.text);
    }
  }
});

it("formats quota reset times in viewer local timezone across timezones, cross-day, and past expiry", () => {
  // Core sends Asia/Shanghai wording in `text`, while UI must always render `resetsAt` in viewer timezone.
  const now = Date.UTC(2026, 0, 1, 5, 0, 0); // 2026-01-01 13:00 Asia/Shanghai | 2025-12-31 21:00 America/Los_Angeles
  const sameDayUtc = Date.UTC(2026, 0, 1, 8, 12, 0); // 16:12 Shanghai (same day), 00:12 LA (next day!)
  const reasonFromCore = { kind: "quota" as const, text: "额度用完，约 16:12 恢复", resetsAt: sameDayUtc };

  // Same day in Asia/Shanghai
  expect(formatCliTeamStopReason(reasonFromCore, now, "Asia/Shanghai")).toBe("额度用完 · 约 16:12 恢复");
  // Different timezone (America/Los_Angeles): crosses midnight -> "明天 00:12"
  expect(formatCliTeamStopReason(reasonFromCore, now, "America/Los_Angeles")).toBe("额度用完 · 约明天 00:12 恢复");
  // UTC same day
  expect(formatCliTeamStopReason(reasonFromCore, now, "UTC")).toBe("额度用完 · 约 08:12 恢复");

  // Tomorrow in Asia/Shanghai (2026-01-02 03:12 CST = 2026-01-01T19:12:00Z)
  const tomorrowCst = Date.UTC(2026, 0, 1, 19, 12, 0);
  expect(formatCliTeamStopReason({ kind: "quota", text: "额度用完，约 03:12 恢复", resetsAt: tomorrowCst }, now, "Asia/Shanghai"))
    .toBe("额度用完 · 约明天 03:12 恢复");

  // Multi-day future (2026-01-03 03:12 CST = 2026-01-02T19:12:00Z)
  const twoDaysLater = Date.UTC(2026, 0, 2, 19, 12, 0);
  expect(formatCliTeamStopReason({ kind: "quota", text: "额度用完，约 03:12 恢复", resetsAt: twoDaysLater }, now, "Asia/Shanghai"))
    .toBe("额度用完 · 约 1月3日 03:12 恢复");

  // Past / expired resetsAt
  expect(formatCliTeamStopReason({ kind: "quota", text: "额度用完，约 12:00 恢复", resetsAt: now - 60_000 }, now, "Asia/Shanghai"))
    .toBe("额度用完 · 应已恢复");
  expect(formatCliTeamStopReason({ kind: "quota", text: "额度用完，约 13:00 恢复", resetsAt: now }, now, "Asia/Shanghai"))
    .toBe("额度用完 · 应已恢复");

  // Quota without resetsAt keeps base text
  expect(formatCliTeamStopReason({ kind: "quota", text: "额度用完" }, now, "Asia/Shanghai")).toBe("额度用完");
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
