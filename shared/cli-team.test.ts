import { expect, it } from "vitest";
import { DEFAULT_TEAM_SETTINGS, isCliTeamCommand, parsePureNexCommand, parseTeamSettings, stripTeamMessageFraming } from "./cli-team.ts";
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

it("supports --assignment on ask, escalate, and note while rejecting malformed assignment flags", () => {
  expect(parsePureNexCommand('nex ask --assignment assign-2 --text "确认边界"')).toMatchObject({ subcommand: "ask" });
  expect(parsePureNexCommand('nex escalate --assignment=assign-2 --file ".nex-team/blocker.md"')).toMatchObject({ subcommand: "escalate" });
  expect(parsePureNexCommand('nex note --assignment assign-2 --text "进行中"')).toMatchObject({ subcommand: "note" });
  expect(parsePureNexCommand('nex ask --assignment assign-2 --assignment assign-3 --text "x"')).toBeNull();
  expect(parsePureNexCommand('nex escalate --assignment --file ".nex-team/blocker.md"')).toBeNull();
  expect(stripTeamMessageFraming("正文内容\n\n完成后请再次运行 `nex report --assignment assign-2`")).toBe("正文内容");
});
