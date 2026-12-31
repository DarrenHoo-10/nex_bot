import { expect, it } from "vitest";
import { DEFAULT_TEAM_SETTINGS, isCliTeamCommand, parsePureNexCommand, parseTeamSettings } from "./cli-team.ts";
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

it("keeps message IDs, text and scoped file reads distinct from worker sends", () => {
  expect(isCliTeamCommand("message")).toBe(true);
  expect(parsePureNexCommand("nex message --id --json")).toMatchObject({ subcommand: "message", fileArgs: [] });
  expect(parsePureNexCommand('nex message remote:codex:thread --text "hi there"')).toMatchObject({ fileArgs: [] });
  expect(parsePureNexCommand('nex message wb1 --file="a b.txt"')).toMatchObject({ fileArgs: ["a b.txt"] });
  for (const args of [
    "--id a", "--id --text hi", "--id --approved", "--id --id", "wb1", "wb1 --text one --text two",
    "wb1 --file note --text hi", "wb1 --steer --text hi", "wb1 --text hi --sender me",
    'wb1 --text "  "', "wb1 --text hi && whoami", "wb1 --file --id", "wb1 --file a --file b",
  ]) expect(parsePureNexCommand("nex message " + args), args).toBeNull();
  expect(parsePureNexCommand("nex send claude-1 --steer --text hi")).toMatchObject({ subcommand: "send" });
});
