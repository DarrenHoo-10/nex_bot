import { expect, it } from "vitest";
import { DEFAULT_TEAM_SETTINGS, cliTeamStopReason, isCliTeamCommand, parsePureNexCommand, parseTeamSettings, parseTeamWorker } from "./cli-team.ts";
import { isCliAccountEngine } from "./cli-accounts.ts";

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

it("redacts team stop reasons and parses provider reset windows", () => {
  const now = Date.UTC(2026, 11, 29, 10, 0, 0);
  expect(cliTeamStopReason("Individual quota reached. Resets in 3h55m19s.", now)).toMatchObject({ kind: "quota", resetsAt: now + ((3 * 3600 + 55 * 60 + 19) * 1000) });
  expect(cliTeamStopReason("HTTP 401 authentication_error", now)).toMatchObject({ kind: "auth", text: "登录失效" });
  expect(cliTeamStopReason("connection reset by peer", now)).toMatchObject({ kind: "network" });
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
