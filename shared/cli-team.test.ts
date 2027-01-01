import { expect, it } from "vitest";
import {
  DEFAULT_TEAM_SETTINGS,
  cliTeamStopReason,
  formatCliTeamStopReason,
  isCliTeamCommand,
  isTeamBoardWriteAction,
  parseCliTeamBoardReadResult,
  parseCliTeamBoardWriteResult,
  parsePureNexCommand,
  parseSharedBoardEntry,
  parseTeamSettings,
  parseTeamWorker,
  SHARED_BOARD_MAX_LEASE_MINUTES,
  SHARED_BOARD_MAX_SUMMARY_CHARS,
  SHARED_BOARD_MIN_LEASE_MINUTES,
} from "./cli-team.ts";
import { parseNexBoardArgs } from "./cli-board-args.mjs";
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

it("distinguishes pool IDs, current worker names and scoped start options in pure commands", () => {
  expect(isCliTeamCommand("park")).toBe(true);
  expect(isCliTeamCommand("pool")).toBe(true);
  for (const command of [
    "status --pool --json", "pool list", "pool list --area groups/api --role=实现", "pool remove W03", "park codex-2",
  ]) {
    expect(parsePureNexCommand("nex " + command)).toMatchObject({ subcommand: command.split(" ")[0], fileArgs: [] });
  }
  for (const selector of ["auto", "never", "W03", "W0A"]) {
    expect(parsePureNexCommand(`nex start codex --area=groups/api --reuse ${selector} --in here --file spec.md`))
      .toMatchObject({ subcommand: "start", inArg: "here", fileArgs: ["spec.md"] });
  }
  for (const command of [
    "status --pool=true", "status --pool --pool", "pool", "pool list W03", "pool remove", "pool remove codex-2",
    "pool remove W03 --role 实现", "pool list --role", "pool list --area a --area=b", "pool list --area ../repo",
    "pool list --run-id other", "pool list --file plan.md", "park", "park W03", "park codex-2 codex-3", "park codex-2 && whoami",
    "start codex --reuse", "start codex --reuse codex-2", "start codex --reuse auto --reuse=never", "start codex --pool",
    "start codex --area --device other", "start codex --area=a --area b", "send codex-2 --reuse never", "models --area api",
  ]) {
    expect(parsePureNexCommand("nex " + command), command).toBeNull();
  }
});

it("parses standalone nex board CLI commands and rejects invalid flags, foreign scope options, or shell chaining", () => {
  expect(isCliTeamCommand("board")).toBe(true);
  expect(isTeamBoardWriteAction("read")).toBe(false);
  for (const action of ["post", "update", "claim", "renew", "resolve", "delete"]) {
    expect(isTeamBoardWriteAction(action)).toBe(true);
  }

  expect(parsePureNexCommand("nex board")).toMatchObject({ subcommand: "board", fileArgs: [] });
  expect(parsePureNexCommand("nex board --help")).toMatchObject({ subcommand: "board", fileArgs: [] });
  expect(parsePureNexCommand("nex board read")).toMatchObject({ subcommand: "board read", fileArgs: [] });
  expect(parsePureNexCommand("nex board read --after 12 --include-closed --json")).toMatchObject({
    subcommand: "board read",
    fileArgs: [],
  });
  expect(parsePureNexCommand('nex board post --kind finding --text "根因在重放队列" --ref entry:e1 --ref url:https://example.com/pr/1')).toMatchObject({
    subcommand: "board post",
    fileArgs: [],
  });
  expect(parsePureNexCommand("nex board post --kind blocker --file .nex-team/blocker.md")).toMatchObject({
    subcommand: "board post",
    fileArgs: [".nex-team/blocker.md"],
  });
  expect(parsePureNexCommand("nex board post --kind decision --text 新结论 --supersedes e1 --version 2")).toMatchObject({
    subcommand: "board post",
    fileArgs: [],
  });
  expect(parsePureNexCommand('nex board update e1 --version 2 --text "修正摘要" --clear-refs')).toMatchObject({
    subcommand: "board update",
    fileArgs: [],
  });
  expect(parsePureNexCommand("nex board claim e1 --version 2 --lease 30")).toMatchObject({
    subcommand: "board claim",
    fileArgs: [],
  });
  expect(parsePureNexCommand("nex board renew e1 --version 3 --lease-minutes 15")).toMatchObject({
    subcommand: "board renew",
    fileArgs: [],
  });
  expect(parsePureNexCommand("nex board resolve e1 --version 3 --status dismissed")).toMatchObject({
    subcommand: "board resolve",
    fileArgs: [],
  });
  expect(parsePureNexCommand("nex board delete e1 --version 3")).toMatchObject({
    subcommand: "board delete",
    fileArgs: [],
  });
  expect(parsePureNexCommand(`nex board post --kind finding --text ok --refs '[{"kind":"entry","id":"e1"}]'`)).toMatchObject({
    subcommand: "board post",
    fileArgs: [],
  });

  // Bare brackets on --refs could expand as a shell glob.
  expect(parsePureNexCommand('nex board post --kind finding --text ok --refs [{"kind":"entry","id":"e1"}]')).toBeNull();
  // Scope/clientId/identity options and invalid values are rejected.
  expect(parsePureNexCommand("nex board read --group-id g1")).toBeNull();
  expect(parsePureNexCommand("nex board read --scope group")).toBeNull();
  expect(parsePureNexCommand("nex board read --work-id w1")).toBeNull();
  expect(parsePureNexCommand("nex board post --kind finding --text ok --client-id c1")).toBeNull();
  expect(parsePureNexCommand("nex board post --kind invalid --text ok")).toBeNull();
  expect(parsePureNexCommand("nex board post --kind finding --text ok --version 1")).toBeNull();
  expect(parsePureNexCommand("nex board post --kind finding --text ok --supersedes e1")).toBeNull();
  expect(parsePureNexCommand("nex board post --kind finding --text ok --ref message:m1")).toBeNull();
  expect(parsePureNexCommand("nex board post --kind finding --text ok --refs notes.json")).toBeNull();
  expect(SHARED_BOARD_MAX_SUMMARY_CHARS).toBe(300);
  expect(SHARED_BOARD_MIN_LEASE_MINUTES).toBe(1);
  expect(SHARED_BOARD_MAX_LEASE_MINUTES).toBe(30);
  expect(parsePureNexCommand(`nex board post --kind finding --text "${"a".repeat(300)}"`)).toMatchObject({
    subcommand: "board post",
    fileArgs: [],
  });
  expect(parsePureNexCommand(`nex board post --kind finding --text "${"a".repeat(301)}"`)).toBeNull();
  expect(parsePureNexCommand("nex board claim e1 --version 0")).toBeNull();
  expect(parsePureNexCommand("nex board claim e1 --version 1 --lease 31")).toBeNull();
  expect(parsePureNexCommand("nex board update e1 --text ok")).toBeNull();
  expect(parsePureNexCommand("nex board claim e1")).toBeNull();
  expect(parsePureNexCommand("nex board renew e1")).toBeNull();
  expect(parsePureNexCommand("nex board resolve e1")).toBeNull();
  expect(parsePureNexCommand("nex board delete e1")).toBeNull();
  expect(parsePureNexCommand("nex board resolve e1 --version 1 --status open")).toBeNull();
  expect(parsePureNexCommand("nex board read && whoami")).toBeNull();
  expect(parsePureNexCommand("nex board post --kind finding --text hi \\--file secret.txt")).toBeNull();

  expect(parseNexBoardArgs(["post", "--kind", "finding", "--text", "a", "--file", "a.md"])).toEqual({
    ok: false,
    error: "不能同时指定 --text/--summary 和 --file",
  });
  expect(parseNexBoardArgs(["post", "--kind", "finding", "--text", "字".repeat(301)])).toEqual({
    ok: false,
    error: "选项 --text 不能超过 300 字",
  });
  expect(parseNexBoardArgs(["claim", "e1", "--version", "1", "--lease", "31"])).toEqual({
    ok: false,
    error: "选项 --lease 必须为 1–30 的整数",
  });
  for (const sub of ["update", "claim", "renew", "resolve", "delete"]) {
    expect(parseNexBoardArgs([sub, "e1"])).toEqual({
      ok: false,
      error: "缺少版本号，请传 --version <v>",
    });
  }
  expect(parseNexBoardArgs(["update", "e1", "--version", "2", "--ref", "entry:e0", "--clear-refs"])).toEqual({
    ok: false,
    error: "不能同时使用 --clear-refs 和 --ref/--refs",
  });
  expect(parseNexBoardArgs(["read", "--after-seq", "7", "--all", "--json"])).toMatchObject({
    ok: true,
    sub: "read",
    json: true,
    flags: { after: "7", "include-closed": true },
  });
});

it("parses camelCase shared board entries and team board read/write wire results strictly", () => {
  const entry = parseSharedBoardEntry({
    id: "ent-1",
    kind: "task",
    summary: "补齐团队板 CLI 入口",
    status: "claimed",
    authorId: "owner",
    assigneeId: "agy-1",
    version: 2,
    updatedSeq: 5,
    updatedAt: 1_767_200_000_000,
    leaseUntil: 1_767_200_900_000,
    refs: [{ kind: "entry", id: "ent-0" }, { kind: "url", id: "https://example.com/spec" }],
  });
  expect(entry).toEqual({
    id: "ent-1",
    kind: "task",
    summary: "补齐团队板 CLI 入口",
    status: "claimed",
    authorId: "owner",
    assigneeId: "agy-1",
    version: 2,
    updatedSeq: 5,
    updatedAt: 1_767_200_000_000,
    leaseUntil: 1_767_200_900_000,
    refs: [{ kind: "entry", id: "ent-0" }, { kind: "url", id: "https://example.com/spec" }],
  });
  expect(parseCliTeamBoardReadResult({ boardSeq: 5, entries: [entry], deletedIds: ["ent-old"], reset: false })).toEqual({
    boardSeq: 5,
    entries: [entry],
    deletedIds: ["ent-old"],
    reset: false,
  });
  expect(parseCliTeamBoardWriteResult({ boardSeq: 6, entry })).toEqual({ boardSeq: 6, entry });
  expect(parseCliTeamBoardWriteResult({ boardSeq: 7 })).toEqual({ boardSeq: 7 });

  expect(parseSharedBoardEntry({ id: "e", kind: "unknown", summary: "x", status: "open", authorId: "lead", version: 1, updatedSeq: 1, updatedAt: 1 })).toBeNull();
  expect(parseCliTeamBoardReadResult({ boardSeq: -1, entries: [] })).toBeNull();
  expect(parseCliTeamBoardWriteResult({ boardSeq: 1, entry: { bad: true } })).toBeNull();
});
