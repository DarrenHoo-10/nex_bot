import { describe, expect, it } from "vitest";

import {
  canCompactSession,
  cliPermissionLabel,
  cliRegenerationTarget,
  cliPermissionModes,
  isInterruptRecord,
  CLI_ATTACH_MAX_BYTES,
  CLI_EFFORTS,
  CLI_ENGINES,
  CLI_LINK_FRAME_MAX,
  CLI_MODELS,
  CLI_OUTDATED_TEXT,
  base64DecodedLength,
  hasCliFeature,
  isCliEffort,
  isCliModel,
  CLI_ERROR_CODES,
  CLI_ERROR_TEXT,
  CLI_LIMITS,
  CLI_OP_MUTATING,
  CLI_OP_TIMEOUT_MS,
  CLI_OPS,
  clampTermSize,
  cliKey,
  cliModelDisplayLabel,
  cliModelProviderGroups,
  cliRef,
  isAbsoluteCwd,
  isCliEngine,
  isExternalCliSession,
  isCliKey,
  isCliRef,
  isSafeCliArg,
  ITEM_TEXT_MAX,
  MAX_ITEMS_PER_MESSAGE,
  MAX_SEND_TEXT,
  MAX_SESSIONS,
  parseClientMessage,
  parseCliAgentsCapability,
  parseCliItem,
  parseCliItems,
  parseCliKey,
  parseCliModelCatalog,
  parseCliOpArgs,
  parseCliOpResult,
  parseCliRef,
  parseCliRequestView,
  parseCliSessionView,
  parseCliSessionWire,
  parseCoreCliMessage,
  parseDeviceCliMessage,
  parseLeadingMemoryContext,
  parseSentAnnotations,
  splitCliPastes,
  parseServerMessage,
  stripLeadingMemoryContext,
  summarizeUserMessage,
  SUMMARY_MAX,
  TURN_PREVIEW_MAX,
  TERM_DEFAULT,
  TERM_LIMITS,
  TOOL_OUTPUT_MAX,
  truncateUtf8,
  utf8ByteLength,
  type CliItem,
  type CliOp,
} from "./cli-agents.ts";

const UUID = "3f2b8c1e-9a4d-4e7b-8c55-0a1b2c3d4e5f";

function wire(extra: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    engine: "claude",
    nativeId: UUID,
    configDir: "C:\\Users\\me\\.claude",
    cwd: "D:\\work\\app",
    title: "Fix the build",
    state: "running",
    lastActivityAt: 1_763_000_000_000,
    ...extra,
  };
}

function view(extra: Record<string, unknown> = {}): Record<string, unknown> {
  return { ...wire(), key: `dev-1:claude:${UUID}`, deviceId: "dev-1", hidden: false, online: true, ...extra };
}

it("accepts Pi protocol launches, provider paths, managed sessions and native compact", () => {
  const ref = "pi:" + UUID, model = "cloudflare-workers-ai/@cf/a/b";
  expect(parseCliOpArgs("start", { engine: "pi", cwd: "/code", model, effort: "minimal" })).toMatchObject({ model });
  expect(isCliModel("@cf/a")).toBe(false);
  expect(cliPermissionModes("pi")).toEqual(["readonly", "ask", "edits", "full"]);
  expect(parseCliOpResult("start", { ref, cwd: "/code" })).toEqual({ ref, cwd: "/code" });
  expect(parseCliOpResult("continue", { ref })).toEqual({ ref });
  const session = parseCliSessionView(view({ key: "dev-1:" + ref, engine: "pi", sendVia: "rpc", liveIn: "background" }))!;
  expect(canCompactSession(session, ["compact"])).toBe(true);
  expect(isExternalCliSession(session)).toBe(false);
  expect(isExternalCliSession({ state: "idle", liveIn: "terminal" })).toBe(true);
  expect(isExternalCliSession({ state: "idle", liveIn: "background", sendVia: "acp" })).toBe(false);
  expect(isExternalCliSession({ state: "stopped" })).toBe(false);
  expect(parseCliOpArgs("compact", { ref, requestedAt: 1, instructions: "focus" })).toMatchObject({ instructions: "focus" });
});

const capability = {
  version: 1,
  engines: ["claude", "codex"],
  terminal: { name: "herdr-core", version: "0.1.21", ready: true },
};

const ALL_ITEMS: CliItem[] = [
  { kind: "user", id: "u1", ts: 1, text: "hi", images: ["C:\\a.png"], queued: true },
  { kind: "assistant", id: "a1:0", ts: 2, text: "hello" },
  { kind: "thinking", id: "a1:1", ts: 3, text: "hmm" },
  { kind: "tool", id: "a1:2", ts: 4, name: "Bash", input: "ls", status: "ok", output: "x" },
  { kind: "tool", id: "a1:3", ts: 5, name: "Bash", input: "ls", status: "running" },
  { kind: "notice", id: "n1", ts: 6, level: "error", text: "boom" },
  { kind: "turn", id: "t1", ts: 7, phase: "aborted" },
];

describe("refs and keys", () => {
  it("round trips ref and key", () => {
    const ref = cliRef("codex", UUID);
    expect(ref).toBe(`codex:${UUID}`);
    expect(parseCliRef(ref)).toEqual({ engine: "codex", nativeId: UUID });
    const key = cliKey("dev-abc-1", ref);
    expect(key).toBe(`dev-abc-1:codex:${UUID}`);
    expect(parseCliKey(key)).toEqual({ deviceId: "dev-abc-1", engine: "codex", nativeId: UUID, ref });
    expect(isCliRef(ref)).toBe(true);
    expect(isCliKey(key)).toBe(true);
  });

  it("allows dashes in device and native ids", () => {
    expect(parseCliKey("a-b-c:claude:x-y-z")).toMatchObject({ deviceId: "a-b-c", nativeId: "x-y-z" });
  });

  it("rejects malformed refs and keys", () => {
    for (const bad of [
      "",
      "claude",
      "claude:",
      ":x",
      "gemini:x",
      "claude:a:b",
      "claude:../x",
      "claude:-x",
      "claude:a b",
      "claude:a/b",
      `claude:${"a".repeat(201)}`,
      5,
      null,
      undefined,
      {},
    ]) {
      expect(parseCliRef(bad), String(bad)).toBeNull();
    }
    for (const bad of [
      "",
      "dev:claude",
      "dev:claude:x:y",
      ":claude:x",
      "dev:gemini:x",
      "d:ev:claude:x",
      `${"d".repeat(129)}:claude:x`,
      "dev:claude:",
      "dev :claude:x",
      7,
      null,
    ]) {
      expect(parseCliKey(bad), String(bad)).toBeNull();
    }
  });

  it("throws from the builders on invalid parts", () => {
    expect(() => cliRef("gemini" as "claude", "x")).toThrow(TypeError);
    expect(() => cliRef("claude", "a:b")).toThrow(TypeError);
    expect(() => cliRef("claude", "")).toThrow(TypeError);
    expect(() => cliKey("a:b", "claude:x")).toThrow(TypeError);
    expect(() => cliKey("dev", "claude")).toThrow(TypeError);
  });

  it("isCliEngine", () => {
    expect(isCliEngine("claude")).toBe(true);
    expect(isCliEngine("codex")).toBe(true);
    expect(isCliEngine("Claude")).toBe(false);
    expect(isCliEngine(undefined)).toBe(false);
  });
});

describe("utf8 helpers", () => {
  it("returns the text unchanged when it fits", () => {
    expect(truncateUtf8("hello", 5)).toBe("hello");
    expect(truncateUtf8("你好", 6)).toBe("你好");
    expect(truncateUtf8("", 0)).toBe("");
  });

  it("cuts ASCII at the byte limit", () => {
    expect(truncateUtf8("hello", 3)).toBe("hel");
    expect(truncateUtf8("hello", 0)).toBe("");
    expect(truncateUtf8("hello", -4)).toBe("");
    expect(truncateUtf8("hello", Number.NaN)).toBe("");
  });

  it("never splits a CJK character", () => {
    expect(truncateUtf8("你好世界", 7)).toBe("你好");
    expect(truncateUtf8("你好世界", 8)).toBe("你好");
    expect(truncateUtf8("你好世界", 9)).toBe("你好世");
    expect(truncateUtf8("你好世界", 2)).toBe("");
  });

  it("never splits a surrogate pair", () => {
    const text = "a😀b😀";
    expect(truncateUtf8(text, 1)).toBe("a");
    expect(truncateUtf8(text, 4)).toBe("a");
    expect(truncateUtf8(text, 5)).toBe("a😀");
    expect(truncateUtf8(text, 6)).toBe("a😀b");
    expect(truncateUtf8(text, 9)).toBe("a😀b");
    expect(truncateUtf8(text, 10)).toBe(text);
  });

  it("always fits the limit and decodes cleanly", () => {
    const text = "x你😀y".repeat(200);
    for (const limit of [1, 2, 3, 4, 5, 17, 100, 1000]) {
      const cut = truncateUtf8(text, limit);
      expect(utf8ByteLength(cut)).toBeLessThanOrEqual(limit);
      expect(text.startsWith(cut)).toBe(true);
      expect(cut).not.toContain("\uFFFD");
    }
  });

  it("counts a lone surrogate as three bytes like TextEncoder", () => {
    const text = "a\uD800b";
    expect(utf8ByteLength(text)).toBe(5);
    expect(truncateUtf8(text, 3)).toBe("a");
    expect(truncateUtf8(text, 4)).toBe("a\uD800");
  });
});

describe("clampTermSize", () => {
  it("passes valid sizes through", () => {
    expect(clampTermSize(100, 30)).toEqual({ cols: 100, rows: 30 });
  });
  it("clamps to the limits", () => {
    expect(clampTermSize(1, 1)).toEqual({ cols: TERM_LIMITS.minCols, rows: TERM_LIMITS.minRows });
    expect(clampTermSize(9999, 9999)).toEqual({ cols: TERM_LIMITS.maxCols, rows: TERM_LIMITS.maxRows });
    expect(clampTermSize(-5, 0)).toEqual({ cols: TERM_LIMITS.minCols, rows: TERM_LIMITS.minRows });
  });
  it("rounds and defaults non-numbers", () => {
    expect(clampTermSize(80.6, 24.4)).toEqual({ cols: 81, rows: 24 });
    expect(clampTermSize(undefined, "x")).toEqual(TERM_DEFAULT);
    expect(clampTermSize(Number.NaN, Number.POSITIVE_INFINITY)).toEqual(TERM_DEFAULT);
  });
});

describe("isSafeCliArg", () => {
  it("accepts plain tokens", () => {
    for (const ok of ["--resume", UUID, "cli-claude-ab12", "a/b:c=d.e", "--session-id"]) {
      expect(isSafeCliArg(ok), ok).toBe(true);
    }
  });
  it("rejects shell metacharacters, spaces and non-strings", () => {
    for (const bad of ["", "a b", "a;b", "a&b", "a|b", "$(x)", "`x`", "a\nb", "a\"b", "a'b", "a%b", "a\\b", "你好", 1, null]) {
      expect(isSafeCliArg(bad), String(bad)).toBe(false);
    }
  });
});

describe("isAbsoluteCwd", () => {
  it("accepts Windows drive, UNC and POSIX paths", () => {
    for (const ok of ["C:\\", "D:\\work\\app", "c:/work", "\\\\server\\share", "\\\\server\\share\\dir", "//server/share", "/", "/home/me/app"]) {
      expect(isAbsoluteCwd(ok), ok).toBe(true);
    }
  });
  it("rejects relative, device and malformed paths", () => {
    for (const bad of ["", "app", "./app", "../app", "C:", "C:app", "~", "~/app", "\\\\", "\\\\server", "\\\\?\\C:\\x", "\\\\.\\pipe\\x", "//x", "/a\0b", `/${"a".repeat(CLI_LIMITS.cwd)}`, 5, null]) {
      expect(isAbsoluteCwd(bad), String(bad)).toBe(false);
    }
  });
});

describe("constants and tables", () => {
  it("has a text for every error code", () => {
    for (const code of CLI_ERROR_CODES) expect(CLI_ERROR_TEXT[code].length).toBeGreaterThan(0);
    expect(CLI_ERROR_TEXT.open_elsewhere).toBe("这个会话正在电脑上运行");
    expect(Object.keys(CLI_ERROR_TEXT).sort()).toEqual([...CLI_ERROR_CODES].sort());
  });
  it("has a timeout for every op and marks the mutating ones", () => {
    for (const op of CLI_OPS) expect(CLI_OP_TIMEOUT_MS[op]).toBeGreaterThan(0);
    expect(CLI_OP_TIMEOUT_MS).toMatchObject({
      read: 15_000,
      watch: 5000,
      unwatch: 5000,
      start: 30_000,
      continue: 30_000,
      send: 70_000,
      steer: 70_000,
      interrupt: 10_000,
      answer: 10_000,
      git: 20_000,
      search: 10_000,
      attach: 60_000,
      archive: 20_000,
      delete: 20_000,
      account_shell_scan: 20_000,
      account_shell_import: 30_000,
    });
    expect([...CLI_OP_MUTATING].sort()).toEqual([
      "account_remove", "account_set_default", "account_shell_import", "account_upsert", "answer", "archive",
      "auth_cancel", "auth_start", "auth_submit", "compact", "continue", "delete",
      "harness_install", "harness_upgrade", "interrupt", "send", "start", "steer", "stop_session",
    ]);
  });
});

describe("parseCliSessionWire", () => {
  it("keeps worker storage separate from archive state", () => {
    const item = wire({ workerSpace: true, archived: true });
    expect(parseCliSessionWire(item)).toEqual(item);
    expect(parseCliSessionWire(wire({ workerSpace: "true" }))).toBeNull();
  });

  it("accepts a minimal row", () => {
    expect(parseCliSessionWire(wire())).toEqual(wire());
  });

  it("accepts every optional field", () => {
    const full = wire({
      engine: "codex",
      gitBranch: "main",
      state: "waiting",
      waitingFor: "approval",
      liveIn: "nexbot",
      terminal: "term-1",
      sendVia: "inbox",
      model: "gpt-5",
      cliVersion: "1.2.3",
      writerUnknown: true,
      archived: true,
    });
    expect(parseCliSessionWire(full)).toEqual(full);
  });

  it("retains reported session effort and ignores unknown levels without inventing a default", () => {
    expect(parseCliSessionWire(wire({ effort: "xhigh" }))?.effort).toBe("xhigh");
    expect(parseCliSessionView(view({ effort: "xhigh" }))?.effort).toBe("xhigh");
    expect(parseCliSessionView(view({ effort: "ultra" }))).toEqual(view());
    expect(parseCliSessionWire(wire({ effort: 1 }))).toEqual(wire());
    expect(parseCliSessionWire(wire({ titleSource: "native" }))?.titleSource).toBe("native");
    expect(parseCliSessionView(view({ titleSource: "memory" }))?.titleSource).toBe("memory");
    expect(parseCliSessionView(view({ titleSource: "bogus" }))).toEqual(view());
  });

  it("carries repoRoot and forkOf, and validates them", () => {
    const placed = wire({ repoRoot: "D:\\ProgrammingProjects\\nex_bot", forkOf: UUID });
    expect(parseCliSessionWire(placed)).toEqual(placed);
    expect(parseCliSessionWire(wire({ repoRoot: "r".repeat(CLI_LIMITS.cwd) }))).not.toBeNull();
    for (const bad of [wire({ repoRoot: "" }), wire({ repoRoot: 5 }), wire({ repoRoot: "r".repeat(CLI_LIMITS.cwd + 1) }), wire({ forkOf: "" }), wire({ forkOf: "a:b" }), wire({ forkOf: 3 })]) {
      expect(parseCliSessionWire(bad), JSON.stringify(bad)).toBeNull();
    }
  });

  it("treats undefined optionals as absent and drops unknown keys", () => {
    const parsed = parseCliSessionWire(wire({ gitBranch: undefined, transcript: "C:\\secret.jsonl", extra: 1 }));
    expect(parsed).toEqual(wire());
    expect(parsed).not.toHaveProperty("transcript");
  });

  it("rejects wrong types, enums and ranges", () => {
    for (const bad of [
      null,
      "x",
      [],
      wire({ engine: "gemini" }),
      wire({ engine: 1 }),
      wire({ nativeId: "a:b" }),
      wire({ nativeId: "" }),
      wire({ configDir: 5 }),
      wire({ cwd: null }),
      wire({ title: {} }),
      wire({ state: "paused" }),
      wire({ liveIn: "cloud" }),
      wire({ terminal: "" }),
      wire({ sendVia: "pipe" }),
      wire({ sendVia: 1 }),
      wire({ lastActivityAt: "1" }),
      wire({ lastActivityAt: -1 }),
      wire({ lastActivityAt: 1.5 }),
      wire({ lastActivityAt: Number.NaN }),
      wire({ writerUnknown: "yes" }),
      wire({ archived: "yes" }),
      wire({ gitBranch: 3 }),
      wire({ lastActivityAt: undefined }),
    ]) {
      expect(parseCliSessionWire(bad), JSON.stringify(bad)).toBeNull();
    }
  });

  it("enforces size caps", () => {
    expect(parseCliSessionWire(wire({ title: "t".repeat(CLI_LIMITS.title) }))).not.toBeNull();
    expect(parseCliSessionWire(wire({ title: "t".repeat(CLI_LIMITS.title + 1) }))).toBeNull();
    expect(parseCliSessionWire(wire({ cwd: "c".repeat(CLI_LIMITS.cwd) }))).not.toBeNull();
    expect(parseCliSessionWire(wire({ cwd: "c".repeat(CLI_LIMITS.cwd + 1) }))).toBeNull();
    expect(parseCliSessionWire(wire({ configDir: "c".repeat(CLI_LIMITS.configDir + 1) }))).toBeNull();
    expect(parseCliSessionWire(wire({ gitBranch: "b".repeat(CLI_LIMITS.gitBranch + 1) }))).toBeNull();
    expect(parseCliSessionWire(wire({ waitingFor: "w".repeat(CLI_LIMITS.waitingFor + 1) }))).toBeNull();
    expect(parseCliSessionWire(wire({ terminal: "t".repeat(CLI_LIMITS.terminal + 1) }))).toBeNull();
    expect(parseCliSessionWire(wire({ model: "m".repeat(CLI_LIMITS.model + 1) }))).toBeNull();
    expect(parseCliSessionWire(wire({ cliVersion: "v".repeat(CLI_LIMITS.cliVersion + 1) }))).toBeNull();
  });
});

describe("parseCliSessionView", () => {
  it("accepts a view whose key matches", () => {
    expect(parseCliSessionView(view())).toEqual(view());
    const commands = [{ name: "compact", description: "压缩上下文" }];
    expect(parseCliSessionView(view({ commands }))?.commands).toEqual(commands);
    expect(parseCliSessionView(view({ commands: [{ name: "bad\nname", description: "" }] }))).toBeNull();
  });
  it("rejects a mismatched or missing key, bad device id and bad flags", () => {
    expect(parseCliSessionView(view({ key: `dev-2:claude:${UUID}` }))).toBeNull();
    expect(parseCliSessionView(view({ key: undefined }))).toBeNull();
    expect(parseCliSessionView(view({ deviceId: "a:b", key: `a:b:claude:${UUID}` }))).toBeNull();
    expect(parseCliSessionView(view({ hidden: 0 }))).toBeNull();
    expect(parseCliSessionView(view({ online: "true" }))).toBeNull();
    expect(parseCliSessionView(wire())).toBeNull();
  });
  it("drops invalid or oversized lastSummary without discarding the session or list", () => {
    const exact120 = "汉".repeat(118) + "🟢";
    expect(exact120.length).toBe(120);
    expect(parseCliSessionView(view({ lastSummary: exact120 }))?.lastSummary).toBe(exact120);

    // 119 Han + 1 astral emoji = 120 code points but 121 UTF-16 code units.
    const han119Emoji = "汉".repeat(119) + "🟢";
    expect(Array.from(han119Emoji)).toHaveLength(120);
    expect(han119Emoji.length).toBe(121);

    for (const bad of [han119Emoji, "", null, 42, { text: "x" }]) {
      const parsed = parseCliSessionView(view({ lastSummary: bad }));
      expect(parsed).toEqual(view());
      expect(parsed).not.toHaveProperty("lastSummary");
      const parsedBrief = parseCliSessionView(view({ brief: bad }));
      expect(parsedBrief).toEqual(view());
      expect(parsedBrief).not.toHaveProperty("brief");
    }
    expect(parseCliSessionView(view({ brief: exact120 }))?.brief).toBe(exact120);

    const listMsg = parseServerMessage({
      type: "list",
      devices: [],
      sessions: [view({ lastSummary: han119Emoji })],
    });
    expect(listMsg).toEqual({ type: "list", devices: [], sessions: [view()] });

    const baseTurn = {
      turnId: "t1",
      startedAt: 1000,
      endedAt: 2000,
      outcome: "end" as const,
      prompt: "检查列表",
      reply: "已完成修复。",
      plan: { done: [], doing: null, completed: 0, total: 0 },
      events: [],
      tools: [],
    };
    const validTurns = parseDeviceCliMessage({
      type: "cli.turns",
      ref: `claude:${UUID}`,
      deviceNow: 3000,
      turns: [{ ...baseTurn, replyLead: exact120 }],
    });
    expect(validTurns).toMatchObject({ type: "cli.turns", turns: [{ turnId: "t1", replyLead: exact120 }] });

    for (const bad of [han119Emoji, "", null, 99]) {
      const parsedTurns = parseDeviceCliMessage({
        type: "cli.turns",
        ref: `claude:${UUID}`,
        deviceNow: 3000,
        turns: [{ ...baseTurn, replyLead: bad }],
      });
      expect(parsedTurns).toMatchObject({ type: "cli.turns", turns: [baseTurn] });
      if (parsedTurns?.type === "cli.turns") {
        expect(parsedTurns.turns[0]).not.toHaveProperty("replyLead");
      }
    }
  });
});

describe("conversation transport", () => {
  it("keeps the projection and its turn identity across both hops", () => {
    const ref = `claude:${UUID}`, key = `dev1:${ref}`;
    const turnInfo = { state: "running", startedAt: 2, hasDetails: true, revision: "r2", preview: "checking", activity: "正在读取文件", pages: ["a.html"] };
    const items = [{ id: "u", ts: 2, kind: "user", text: "hello", turnId: "q", turnInfo }];
    const view = "conversation";
    expect(parseCliOpArgs("watch", { ref, view: "both" })).toEqual({ ref, view: "both" });
    expect(parseCliOpArgs("read", { ref, view: "detail", turnId: "q", before: "call" })).toEqual({ ref, view: "detail", turnId: "q", before: "call" });
    expect(parseCliOpArgs("read", { ref, view: "detail" })).toBeNull();
    expect(parseCliOpArgs("read", { ref, activity: true })).toEqual({ ref, activity: true });
    expect(parseCliOpArgs("read", { ref, activity: true, view })).toBeNull();
    const activity = { todos: [{ title: "check", state: "待处理" }], agents: [], jobs: [] };
    expect(parseCliOpResult("read", { items: [], more: false, activity })).toMatchObject({ activity });
    expect(parseCliOpResult("read", { view, items, more: false })).toEqual({ view, items, more: false });
    expect(parseDeviceCliMessage({ type: "cli.items", ref, view, items })).toMatchObject({ view, items });
    expect(parseServerMessage({ type: "items", key, view, items })).toMatchObject({ view, items });
    expect(parseCliItem({ ...items[0], turnInfo: { ...turnInfo, preview: "x".repeat(TURN_PREVIEW_MAX) } })).not.toBeNull();
    expect(parseCliItem({ ...items[0], turnInfo: { ...turnInfo, preview: "x".repeat(TURN_PREVIEW_MAX + 1) } })).toBeNull();
  });
});

describe("parseCliItem / parseCliItems", () => {
  it("round trips every kind", () => {
    for (const entry of ALL_ITEMS) expect(parseCliItem(entry), entry.kind).toEqual(entry);
    expect(parseCliItems(ALL_ITEMS)).toEqual(ALL_ITEMS);
  });

  it("drops unknown keys", () => {
    expect(parseCliItem({ kind: "turn", id: "t", ts: 1, phase: "started", junk: { a: 1 } })).toEqual({
      kind: "turn",
      id: "t",
      ts: 1,
      phase: "started",
    });
  });

  it("rejects unknown kinds, bad enums and missing fields", () => {
    for (const bad of [
      null,
      "x",
      [],
      { kind: "image", id: "i", ts: 1 },
      { kind: "assistant", id: "", ts: 1, text: "x" },
      { kind: "assistant", id: "a", ts: -1, text: "x" },
      { kind: "assistant", id: "a", ts: 1.5, text: "x" },
      { kind: "assistant", id: "a", ts: 1 },
      { kind: "assistant", id: 1, ts: 1, text: "x" },
      { kind: "tool", id: "t", ts: 1, name: "n", input: "i", status: "done" },
      { kind: "tool", id: "t", ts: 1, name: "n", status: "ok" },
      { kind: "tool", id: "t", ts: 1, name: "n", input: "i", status: "ok", output: 5 },
      { kind: "notice", id: "n", ts: 1, level: "warn", text: "x" },
      { kind: "turn", id: "t", ts: 1, phase: "paused" },
      { kind: "user", id: "u", ts: 1, text: "x", images: "a.png" },
      { kind: "user", id: "u", ts: 1, text: "x", images: [1] },
      { kind: "user", id: "u", ts: 1, text: "x", images: [""] },
      { kind: "user", id: "u", ts: 1, text: "x", queued: "yes" },
      { kind: "user", id: "u", ts: 1, text: { nested: { deep: 1 } } },
    ]) {
      expect(parseCliItem(bad), JSON.stringify(bad)).toBeNull();
    }
  });

  it("enforces text caps", () => {
    const a = (text: string) => ({ kind: "assistant", id: "a", ts: 1, text });
    expect(parseCliItem(a("x".repeat(ITEM_TEXT_MAX)))).not.toBeNull();
    expect(parseCliItem(a("x".repeat(ITEM_TEXT_MAX + 1)))).toBeNull();
    const think = (text: string) => ({ kind: "thinking", id: "a", ts: 1, text });
    expect(parseCliItem(think("x".repeat(SUMMARY_MAX)))).not.toBeNull();
    expect(parseCliItem(think("x".repeat(SUMMARY_MAX + 1)))).toBeNull();
    const tool = (extra: Record<string, unknown>) => ({ kind: "tool", id: "t", ts: 1, name: "n", input: "i", status: "ok", ...extra });
    expect(parseCliItem(tool({ output: "x".repeat(TOOL_OUTPUT_MAX) }))).not.toBeNull();
    expect(parseCliItem(tool({ output: "x".repeat(TOOL_OUTPUT_MAX + 1) }))).toBeNull();
    expect(parseCliItem(tool({ input: "x".repeat(SUMMARY_MAX + 1) }))).toBeNull();
    expect(parseCliItem(tool({ name: "x".repeat(CLI_LIMITS.toolName + 1) }))).toBeNull();
    expect(parseCliItem({ kind: "notice", id: "n", ts: 1, level: "info", text: "x".repeat(CLI_LIMITS.noticeText + 1) })).toBeNull();
    expect(parseCliItem(a("x"))).not.toBeNull();
    expect(parseCliItem({ ...a("x"), id: "i".repeat(CLI_LIMITS.itemId + 1) })).toBeNull();
    const images = Array.from({ length: CLI_LIMITS.images + 1 }, () => "C:\\a.png");
    expect(parseCliItem({ kind: "user", id: "u", ts: 1, text: "x", images })).toBeNull();
  });

  it("caps the list and rejects it whole when one item is bad", () => {
    const one = { kind: "turn", id: "t", ts: 1, phase: "started" };
    expect(parseCliItems(Array.from({ length: MAX_ITEMS_PER_MESSAGE }, () => one))).toHaveLength(MAX_ITEMS_PER_MESSAGE);
    expect(parseCliItems(Array.from({ length: MAX_ITEMS_PER_MESSAGE + 1 }, () => one))).toBeNull();
    expect(parseCliItems([one, { kind: "nope" }])).toBeNull();
    expect(parseCliItems("x")).toBeNull();
    expect(parseCliItems({})).toBeNull();
  });
});

describe("parseCliAgentsCapability", () => {
  it("accepts the hello shape and an error", () => {
    expect(parseCliAgentsCapability(capability)).toEqual(capability);
    const failed = { ...capability, terminal: { ...capability.terminal, ready: false, error: "no hc" } };
    expect(parseCliAgentsCapability(failed)).toEqual(failed);
  });
  it("dedupes engines", () => {
    expect(parseCliAgentsCapability({ ...capability, engines: ["claude", "claude"] })?.engines).toEqual(["claude"]);
  });
  it("carries the engines that can fork, and stays valid without them (older executors)", () => {
    expect(parseCliAgentsCapability(capability)).not.toHaveProperty("forkEngines");
    expect(parseCliAgentsCapability({ ...capability, forkEngines: ["claude", "claude", "codex"] })?.forkEngines).toEqual(["claude", "codex"]);
    expect(parseCliAgentsCapability({ ...capability, forkEngines: ["gemini"] })).toBeNull();
    expect(parseCliAgentsCapability({ ...capability, forkEngines: "claude" })).toBeNull();
  });
  it("rejects other versions, engines and terminals", () => {
    for (const bad of [
      null,
      { ...capability, version: 2 },
      { ...capability, version: "1" },
      { ...capability, engines: ["gemini"] },
      { ...capability, engines: "claude" },
      { ...capability, engines: Array.from({ length: CLI_ENGINES.length * 2 + 1 }, () => "claude") },
      { ...capability, terminal: { ...capability.terminal, name: "tmux" } },
      { ...capability, terminal: { ...capability.terminal, ready: 1 } },
      { ...capability, terminal: { ...capability.terminal, version: "" } },
      { ...capability, terminal: { ...capability.terminal, error: "e".repeat(5000) } },
      { ...capability, terminal: undefined },
    ]) {
      expect(parseCliAgentsCapability(bad), JSON.stringify(bad)).toBeNull();
    }
  });
});

describe("parseCliOpArgs", () => {
  it("keeps the bulk history guard across the wire without changing ordinary archives", () => {
    const op = { ref: cliRef("claude", UUID), archived: true };
    expect(parseCliOpArgs("archive", op)).toEqual(op);
    const guarded = { ...op, workerHistoryAt: 123 };
    expect(parseCliOpArgs("archive", guarded)).toEqual(guarded);
    for (const invalid of [-1, "123", 1.5]) {
      expect(parseCliOpArgs("archive", { ...op, workerHistoryAt: invalid })).toBeNull();
    }
  });

  it("restricts dispatch checks to session-scoped, read-only predicates", () => {
    const ref = `codex:${UUID}`;
    expect(CLI_OP_MUTATING.has("dispatch_checks")).toBe(false);
    for (const item of ["git:fetch", "git:status; id", "file:/tmp/a", "file:C:\\tmp", "file:../secret", "file:sub\\..\\a", "file:", "file:a\nb"]) {
      expect(parseCliOpArgs("dispatch_checks", { ref, items: [item] })).toBeNull();
    }
    expect(parseCliOpArgs("dispatch_checks", { ref, items: ["git:clean"], command: "ls" })).toBeNull();
    expect(parseCliOpArgs("dispatch_checks", { ref, items: ["git:clean"], cwd: "/" })).toBeNull();
    expect(parseCliOpArgs("dispatch_checks", { ref, items: Array(7).fill("git:clean") })).toBeNull();
    const unavailable = { checks: [{ item: "git:clean", ok: null, detail: "Git 不可用" }] };
    expect(parseCliOpResult("dispatch_checks", unavailable)).toEqual(unavailable);
    expect(parseCliOpResult("dispatch_checks", { checks: [{ item: "git:clean", ok: false, detail: "" }] })).toBeNull();
  });

  it("keeps commands optional and validates command metadata like skills", () => {
    const row = { name: "plugin:review", description: "Review changes" };
    expect(parseCliOpResult("skills", { skills: [row] })).toEqual({ skills: [row] });
    expect(parseCliOpResult("skills", { skills: [], commands: [{ ...row, body: "private" }] })).toEqual({ skills: [], commands: [row] });
    for (const name of ["/review", "bad\nname", "cmd arg", "x".repeat(129)]) {
      expect(parseCliOpResult("skills", { skills: [], commands: [{ ...row, name }] })).toBeNull();
    }
  });

  it("allows a single compact command, with bounded instructions only on Claude", () => {
    const args = { ref: `claude:${UUID}`, requestedAt: 12345, instructions: "保留设计决定" };
    expect(parseCliOpArgs("compact", args)).toEqual(args);
    for (const instructions of ["a\n/exit", "a\r/exit", "\x1b", "a".repeat(4097)]) {
      expect(parseCliOpArgs("compact", { ...args, instructions })).toBeNull();
    }
    expect(parseCliOpArgs("compact", { ...args, ref: `codex:${UUID}` })).toBeNull();
    expect(parseCliOpArgs("compact", { ref: `agy:${UUID}`, requestedAt: 1 })).toBeNull();
    const op = { type: "cli.op", op: "compact", opId: "op-compact", args, deadlineMs: CLI_OP_TIMEOUT_MS.compact };
    expect(parseCoreCliMessage(op)).toEqual(op);
    expect(parseCoreCliMessage({ ...op, deadlineMs: op.deadlineMs + 1 })).toBeNull();
    expect(parseCliOpResult("compact", {})).toBeNull();
    expect(parseCliOpResult("compact", { skipped: false })).toEqual({ skipped: false });
  });

  it("accepts valid args for every op", () => {
    const ref = `claude:${UUID}`;
    expect(parseCliOpArgs("read", { ref })).toEqual({ ref });
    expect(parseCliOpArgs("read", { ref, before: "a1:2", limit: 40 })).toEqual({ ref, before: "a1:2", limit: 40 });
    expect(parseCliOpArgs("watch", { ref })).toEqual({ ref });
    expect(parseCliOpArgs("watch", { ref, epochFloor: 2 })).toEqual({ ref, epochFloor: 2 });
    expect(parseCliOpArgs("read", { ref, epochFloor: 2, before: "a1:2" })).toEqual({ ref, epochFloor: 2, before: "a1:2" });
    expect(parseCliOpArgs("watch", { ref, epochFloor: 0 })).toBeNull();
    expect(parseCliOpArgs("read", { ref, epochFloor: 1.5 })).toBeNull();
    expect(parseCliOpArgs("unwatch", { ref, junk: 1 })).toEqual({ ref });
    expect(parseCliOpArgs("start", { engine: "codex", cwd: "D:\\work" })).toEqual({ engine: "codex", cwd: "D:\\work" });
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/home/me", cols: 100, rows: 30 })).toEqual({
      engine: "claude",
      cwd: "/home/me",
      cols: 100,
      rows: 30,
    });
    expect(parseCliOpArgs("continue", { ref, cols: 80, rows: 24 })).toEqual({ ref, cols: 80, rows: 24 });
    expect(parseCliOpArgs("send", { ref, text: "你好\nworld" })).toEqual({ ref, text: "你好\nworld" });
    expect(parseCliOpArgs("interrupt", { ref })).toEqual({ ref });
    expect(parseCliOpArgs("archive", { ref, archived: true })).toEqual({ ref, archived: true });
    expect(parseCliOpArgs("archive", { ref, archived: false })).toEqual({ ref, archived: false });
    expect(parseCliOpArgs("delete", { ref })).toEqual({ ref });
  });

  it("limits pre-send settings to validated Claude model and effort selections", () => {
    const send = { ref: `claude:${UUID}`, text: "继续", claudeSettings: { model: "auto/claude-opus-5-5[1m]", effort: "max" } };
    expect(parseCliOpArgs("send", send)).toEqual(send);
    expect(parseCliOpArgs("send", { ...send, ref: `codex:${UUID}` })).toBeNull();
    expect(parseCliOpArgs("send", { ...send, regenerateFrom: "old" })).toBeNull();
    for (const claudeSettings of [{}, { model: "opus\n/clear" }, { effort: "ultra" }, { effort: "high", permissions: "full" }]) {
      expect(parseCliOpArgs("send", { ...send, claudeSettings })).toBeNull();
    }
  });

  it("rejects invalid args", () => {
    const ref = `claude:${UUID}`;
    expect(parseCliOpArgs("archive", { ref })).toBeNull();
    expect(parseCliOpArgs("archive", { ref, archived: "yes" })).toBeNull();
    expect(parseCliOpArgs("delete", { ref: "bad" })).toBeNull();
    expect(parseCliOpArgs("read", { ref: "x" })).toBeNull();
    expect(parseCliOpArgs("read", { ref, limit: 0 })).toBeNull();
    expect(parseCliOpArgs("read", { ref, limit: MAX_ITEMS_PER_MESSAGE + 1 })).toBeNull();
    expect(parseCliOpArgs("read", { ref, before: "" })).toBeNull();
    expect(parseCliOpArgs("read", null)).toBeNull();
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "relative" })).toBeNull();
    expect(parseCliOpArgs("start", { engine: "gemini", cwd: "/x" })).toBeNull();
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", cols: 10 })).toBeNull();
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", rows: 1000 })).toBeNull();
    expect(parseCliOpArgs("continue", { ref, cols: 80.5 })).toBeNull();
    expect(parseCliOpArgs("send", { ref, text: "" })).toBeNull();
    expect(parseCliOpArgs("send", { ref, text: 5 })).toBeNull();
    expect(parseCliOpArgs("send", { ref, text: "x".repeat(MAX_SEND_TEXT + 1) })).toBeNull();
    expect(parseCliOpArgs("interrupt", {})).toBeNull();
    expect(parseCliOpArgs("bogus" as "read", { ref })).toBeNull();
    expect(parseCliOpArgs("__proto__" as "read", { ref })).toBeNull();
  });

  it("preserves a Codex team resume and its binding through start parsing", () => {
    const resume = { ref: cliRef("codex", UUID), sourceRunId: "run-1", bindingId: "bind-2", checkpointAt: 0 };
    const team = { runId: "run-2", workerName: "codex-2", taskId: "task-2", dispatchId: "dispatch-2", resume };
    const args = { engine: "codex", cwd: "/repo", team };
    const op = { type: "cli.op", op: "start", opId: "op-2", args, deadlineMs: 30_000 };
    expect(parseCoreCliMessage(op)).toEqual(op);
    expect(parseCliOpArgs("start", args)?.team?.resume).not.toBe(resume);
    const result = { ref: resume.ref, terminal: "t-2", cwd: "/repo", teamBindingId: resume.bindingId };
    expect(parseCliOpResult("start", result)).toEqual(result);
    for (const teamBindingId of ["", " ", "a b", "x".repeat(129), 1, null]) {
      expect(parseCliOpResult("start", { ...result, teamBindingId })).toBeNull();
    }
    const fresh = {
      engine: "codex", cwd: "/repo", team: { runId: "run-2", workerName: "codex-2" },
      worktree: { requestId: "new-tree", branch: "feature" },
    };
    expect(parseCliOpArgs("start", fresh)).toEqual(fresh);
    for (const conflict of [
      { worktree: fresh.worktree }, { forkFrom: resume.ref }, { engine: "claude" }, { branch: "feature" },
      { createDir: true }, { ref: resume.ref }, { parentId: "prior" }, { handoffContext: "summary" }, { prompt: "old" },
    ]) {
      expect(parseCliOpArgs("start", { ...args, ...conflict })).toBeNull();
    }
  });

  it("rejects the entire start instead of silently stripping an invalid resume", () => {
    const valid = { ref: cliRef("codex", UUID), sourceRunId: "old", bindingId: "current", checkpointAt: Number.MAX_SAFE_INTEGER };
    const start = (resume: unknown) => parseCliOpArgs("start", {
      engine: "codex", cwd: "/repo", team: { runId: "new", workerName: "codex-1", resume },
    });
    expect(start(valid)?.team?.resume).toEqual(valid);
    expect(start({ ...valid, sourceRunId: "new" })).toBeNull();
    for (const invalid of [null, false, [], {}, "codex:thread"]) expect(start(invalid)).toBeNull();
    for (const ref of [undefined, "codex:", "codex:pending-123", "codex:../old", "dev:codex:thread", "claude:thread"]) {
      expect(start({ ...valid, ref })).toBeNull();
    }
    for (const checkpointAt of [undefined, null, "12", -1, 1.5, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1]) {
      expect(start({ ...valid, checkpointAt })).toBeNull();
    }
    for (const id of [undefined, null, "", " ", "x y", 3, "a".repeat(129)]) {
      expect(start({ ...valid, sourceRunId: id })).toBeNull();
      expect(start({ ...valid, bindingId: id })).toBeNull();
    }
  });

  it("accepts forkFrom for the engine being started and nothing else", () => {
    const parent = `claude:${UUID}`;
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", forkFrom: parent })).toEqual({ engine: "claude", cwd: "/x", forkFrom: parent });
    // an old device drops the unknown key; one that knows it must not accept a parent of another engine
    expect(parseCliOpArgs("start", { engine: "codex", cwd: "/x", forkFrom: parent })).toBeNull();
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", forkFrom: "claude:" })).toBeNull();
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", forkFrom: UUID })).toBeNull();
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", forkFrom: 5 })).toBeNull();
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", forkFrom: undefined })).toEqual({ engine: "claude", cwd: "/x" });
  });

  it("limits send text by bytes, not characters", () => {
    const ref = `claude:${UUID}`;
    expect(parseCliOpArgs("send", { ref, text: "x".repeat(MAX_SEND_TEXT) })).not.toBeNull();
    // 11000 CJK characters is under 32768 characters but 33000 bytes
    expect(parseCliOpArgs("send", { ref, text: "你".repeat(11_000) })).toBeNull();
    expect(parseCliOpArgs("send", { ref, text: "你".repeat(10_922) })).not.toBeNull();
  });
});

describe("parseCliOpResult", () => {
  const ref = `codex:${UUID}`;
  it("accepts valid results", () => {
    expect(parseCliOpResult("read", { items: ALL_ITEMS, more: true })).toEqual({ items: ALL_ITEMS, more: true });
    expect(parseCliOpResult("watch", {})).toEqual({});
    expect(parseCliOpResult("unwatch", { x: 1 })).toEqual({});
    expect(parseCliOpResult("start", { ref, terminal: "t-1" })).toEqual({ ref, terminal: "t-1" });
    expect(parseCliOpResult("start", { ref: `agy:${UUID}`, cwd: "D:\\work" })).toEqual({ ref: `agy:${UUID}`, cwd: "D:\\work" });
    expect(parseCliOpResult("start", { ref: `zcode:${UUID}`, cwd: "D:\\work" })).toEqual({ ref: `zcode:${UUID}`, cwd: "D:\\work" });
    expect(parseCliOpResult("continue", { ref, terminal: "t-1" })).toEqual({ ref, terminal: "t-1" });
    expect(parseCliOpResult("continue", { ref: `agy:${UUID}` })).toEqual({ ref: `agy:${UUID}` });
    expect(parseCliOpResult("continue", { ref: `zcode:${UUID}` })).toEqual({ ref: `zcode:${UUID}` });
    expect(parseCliOpResult("send", { turn: 3, started: false })).toEqual({ turn: 3, started: false });
    const queued = { turn: 0, started: false, delivery: "unconfirmed", nativeQueued: true };
    expect(parseCliOpResult("send", queued)).toEqual(queued);
    expect(parseCliOpResult("send", { ...queued, nativeQueued: "yes" })).toBeNull();
    // an idle Claude holding the message for approval on the computer; an older Core drops the field like any extra one
    expect(parseCliOpResult("send", { turn: 0, started: false, delivery: "unconfirmed", held: true })).toEqual({ turn: 0, started: false, delivery: "unconfirmed", held: true });
    expect(parseCliOpResult("send", { turn: 0, started: false, delivery: "unconfirmed", waiting: true, extra: 1 })).toEqual({ turn: 0, started: false, delivery: "unconfirmed", waiting: true });
    expect(parseCliOpResult("interrupt", { outcome: "interrupted" })).toEqual({ outcome: "interrupted" });
    expect(parseCliOpResult("archive", {})).toEqual({});
    expect(parseCliOpResult("delete", {})).toEqual({});
    expect(parseCliOpResult("account_shell_scan", { imports: [] })).toEqual({ imports: [] });
    expect(parseCliOpResult("account_shell_import", { accounts: [] })).toEqual({ accounts: [] });
    const capability = { version: 1, engines: ["codex", "claude"], features: ["probe", "later"], terminal: { name: "herdr-core", version: "0.1.21", ready: true } };
    expect(parseCliOpResult("probe", { capability })).toEqual({ capability: { ...capability, features: ["probe"] } });
    expect(parseCliOpResult("probe", {})).toBeNull();
    expect(parseCliOpResult("probe", { capability: { ...capability, engines: ["vim"] } })).toBeNull();
  });
  it("rejects invalid results", () => {
    expect(parseCliOpResult("archive", null)).toBeNull();
    expect(parseCliOpResult("delete", null)).toBeNull();
    expect(parseCliOpResult("read", { items: [], more: "no" })).toBeNull();
    expect(parseCliOpResult("read", { items: [{ kind: "x" }], more: false })).toBeNull();
    expect(parseCliOpResult("start", { ref: "bad", terminal: "t" })).toBeNull();
    expect(parseCliOpResult("start", { ref, terminal: "" })).toBeNull();
    expect(parseCliOpResult("send", { turn: -1, started: true })).toBeNull();
    expect(parseCliOpResult("send", { turn: 1 })).toBeNull();
    expect(parseCliOpResult("send", { turn: 1, started: true, delivery: "maybe" })).toBeNull();
    expect(parseCliOpResult("send", { turn: 1, started: true, waiting: "yes" })).toBeNull();
    expect(parseCliOpResult("interrupt", { outcome: 1 })).toBeNull();
    expect(parseCliOpResult("watch", null)).toBeNull();
    expect(parseCliOpResult("nope" as "read", {})).toBeNull();
  });
});

describe("parseDeviceCliMessage", () => {
  const ref = `claude:${UUID}`;

  it("accepts every device message", () => {
    const messages = [
      { type: "cli.sessions", full: true, upserts: [wire()], removes: [ref], seq: 4 },
      { type: "cli.sessions", full: false, upserts: [], removes: [], seq: 0 },
      { type: "cli.items", ref, items: ALL_ITEMS },
      { type: "cli.items", ref, items: [], reset: true, more: false },
      { type: "cli.reply", opId: "op-1", ok: true, result: { turn: 1, started: true } },
      { type: "cli.reply", opId: "op-1", ok: false, error: { code: "busy", message: "wait" } },
      { type: "cli.term.opened", sid: 1, cols: 120, rows: 36, observe: false },
      { type: "cli.term.size", sid: 1, cols: 100, rows: 30 },
      { type: "cli.term.closed", sid: 1, reason: "exited", exitCode: 0 },
      { type: "cli.term.closed", sid: 0xffff_ffff, reason: "paused" },
      { type: "cli.term.error", sid: 2, code: "read_only" },
    ];
    for (const message of messages) expect(parseDeviceCliMessage(message), message.type).toEqual(message);
  });

  it("keeps the launch binding on cli.turn and each stopped session, outside browser views", () => {
    const teamBindingId = "bind-2";
    const turn = { type: "cli.turn", ref: cliRef("codex", UUID), turn: 3, endedAt: 123, reason: "end", teamBindingId };
    const stopped = wire({ engine: "codex", state: "stopped", teamBindingId });
    const snapshot = { type: "cli.sessions", full: true, upserts: [wire(), stopped], removes: [], seq: 4 };
    expect(parseDeviceCliMessage(turn)).toEqual(turn);
    expect(parseCliSessionWire(stopped)).toEqual(stopped);
    expect(parseDeviceCliMessage(snapshot)).toEqual(snapshot);
    expect(parseDeviceCliMessage({ ...snapshot, full: false })).toEqual({ ...snapshot, full: false });
    expect(parseDeviceCliMessage({ ...turn, teamBindingId: undefined })).not.toHaveProperty("teamBindingId");
    expect(parseCliSessionWire(wire({ teamBindingId: undefined }))).toEqual(wire());
    expect(parseCliSessionView(view({ teamBindingId }))).toEqual(view());
  });

  it("rejects malformed launch bindings instead of accepting unbound turns or snapshots", () => {
    for (const teamBindingId of [null, true, 1, {}, ["bind"], "", " ", "a b", "x\n", "x".repeat(129)]) {
      const turn = { type: "cli.turn", ref: cliRef("codex", UUID), turn: 1, endedAt: 123, reason: "end", teamBindingId };
      const stopped = wire({ engine: "codex", state: "stopped", teamBindingId });
      expect(parseDeviceCliMessage(turn)).toBeNull();
      expect(parseCliSessionWire(stopped)).toBeNull();
      expect(parseDeviceCliMessage({ type: "cli.sessions", full: true, upserts: [wire(), stopped], removes: [], seq: 4 })).toBeNull();
    }
  });

  it("preserves valid requestId and filters invalid requestId on all 5 device call types", () => {
    const maxId = "r".repeat(CLI_LIMITS.requestId);
    const validCalls = [
      { type: "cli.team.call", callId: "c1", requestId: "req-team-1", ref, command: "start", args: { title: "t" } },
      { type: "cli.team.call", callId: "c1n", requestId: "req-team-1n", ref, command: "devices", args: {}, native: true },
      { type: "cli.team.call", callId: "c2", requestId: maxId, ref: null, command: "open", args: {} },
      { type: "cli.secret.call", callId: "c3", requestId: "req-sec-1", ref, command: "request", args: { scene: "api" } },
      { type: "cli.todo.call", callId: "c4", requestId: "req-todo-1", ref, command: "list", args: {} },
      { type: "cli.memory.call", callId: "c5", requestId: "req-mem-1", ref, command: "search", args: { query: "q" } },
      { type: "cli.kb.call", callId: "c6", requestId: "req-kb-1", ref, command: "search", args: { query: "q" } },
    ] as const;
    for (const msg of validCalls) {
      expect(parseDeviceCliMessage(msg), msg.type).toEqual(msg);
      expect(parseDeviceCliMessage({ ...msg, requestId: `  ${msg.requestId}  ` }), `${msg.type}:trim`).toEqual(msg);
      for (const badReqId of ["", "   ", "x".repeat(CLI_LIMITS.requestId + 1), 123, null, { id: "x" }]) {
        const parsed = parseDeviceCliMessage({ ...msg, requestId: badReqId });
        expect(parsed, `${msg.type}:${JSON.stringify(badReqId)}`).not.toBeNull();
        expect(parsed).not.toHaveProperty("requestId");
      }
    }
  });

  it("requires a managed message request with exactly self or target and plain text", () => {
    const msg = { type: "cli.team.call", callId: "m", requestId: "r", ref, command: "message" };
    const send = { target: "workbench-1", text: "🙂".repeat(1000) };
    for (const args of [{ self: true }, send, { target: "remote:pi:session-1", text: " 一\r\n二\t " }]) {
      expect(parseDeviceCliMessage({ ...msg, args })).toEqual({ ...msg, args });
    }
    for (const args of [
      {}, { self: false }, { self: true, target: send.target }, { ...send, self: true },
      { ...send, sender: "me" }, { ...send, approved: true }, { ...send, ref }, { ...send, native: false },
      { target: "codex:partial", text: "hi" }, { target: " ", text: "hi" }, { target: "a", text: 42 },
      ...["", " \t\r\n", "\0", "\u001b[0m", "\ud800", send.text + "x"].map(text => ({ ...send, text })),
    ]) expect(parseDeviceCliMessage({ ...msg, args })).toBeNull();
    for (const override of [
      { native: true }, { ref: null }, { approved: true }, { sender: "fake" },
      ...[undefined, "", "  ", "r\0", "r".repeat(CLI_LIMITS.requestId + 1)].map(requestId => ({ requestId })),
    ]) expect(parseDeviceCliMessage({ ...msg, args: { self: true }, ...override })).toBeNull();
  });

  it("validates top-level native flag on cli.team.call, limits ref:null to legacy open refusal, and never promotes args.native", () => {
    expect(parseDeviceCliMessage({
      type: "cli.team.call", callId: "n-1", ref, command: "pull", args: {}, native: true,
    })).toEqual({
      type: "cli.team.call", callId: "n-1", ref, command: "pull", args: {}, native: true,
    });
    expect(parseDeviceCliMessage({
      type: "cli.team.call", callId: "n-2", ref, command: "pull", args: { native: true }, native: false,
    })).toEqual({
      type: "cli.team.call", callId: "n-2", ref, command: "pull", args: { native: true },
    });
    expect(parseDeviceCliMessage({
      type: "cli.team.call", callId: "n-3", ref, command: "pull", args: { native: true },
    })).toEqual({
      type: "cli.team.call", callId: "n-3", ref, command: "pull", args: { native: true },
    });
    expect(parseDeviceCliMessage({
      type: "cli.team.call", callId: "o-legacy", ref: null, command: "open", args: { agent: "codex", sourceCwd: "C:/repo" },
    })).toEqual({
      type: "cli.team.call", callId: "o-legacy", ref: null, command: "open", args: { agent: "codex", sourceCwd: "C:/repo" },
    });

    for (const bad of [
      { type: "cli.team.call", callId: "b-1", ref, command: "pull", args: {}, native: "true" },
      { type: "cli.team.call", callId: "b-2", ref, command: "pull", args: {}, native: 1 },
      { type: "cli.team.call", callId: "b-3", ref, command: "pull", args: {}, native: null },
      { type: "cli.team.call", callId: "b-4", ref: null, command: "devices", args: {} },
      { type: "cli.team.call", callId: "b-5", ref: null, command: "start", args: {} },
      { type: "cli.team.call", callId: "b-6", ref: null, command: "pull", args: {} },
      { type: "cli.team.call", callId: "b-7", ref: null, command: "open", args: {}, native: true },
      { type: "cli.secret.call", callId: "s-1", ref: null, command: "list", args: {} },
      { type: "cli.memory.call", callId: "m-1", ref: null, command: "list", args: {} },
      { type: "cli.todo.call", callId: "t-1", ref: null, command: "list", args: {} },
      { type: "cli.kb.call", callId: "k-1", ref: null, command: "list", args: {} },
    ]) {
      expect(parseDeviceCliMessage(bad), JSON.stringify(bad)).toBeNull();
    }

    // Non-team calls drop any unknown top-level `native` key and remain strictly managed-only.
    for (const type of ["cli.secret.call", "cli.todo.call", "cli.memory.call", "cli.kb.call"] as const) {
      const parsed = parseDeviceCliMessage({ type, callId: "x-1", ref, command: "list", args: {}, native: true });
      expect(parsed).toEqual({ type, callId: "x-1", ref, command: "list", args: {} });
      expect(parsed).not.toHaveProperty("native");
    }
  });

  it("rejects invalid input", () => {
    for (const bad of [
      null,
      undefined,
      "cli.resync",
      42,
      [],
      {},
      { type: "cli.resync" },
      { type: "cli.unknown" },
      { type: "__proto__" },
      { type: "cli.sessions", full: "yes", upserts: [], removes: [], seq: 1 },
      { type: "cli.sessions", full: true, upserts: [wire({ engine: "x" })], removes: [], seq: 1 },
      { type: "cli.sessions", full: true, upserts: [], removes: ["claude"], seq: 1 },
      { type: "cli.sessions", full: true, upserts: [], removes: [], seq: -1 },
      { type: "cli.sessions", full: true, upserts: [], removes: [], seq: 1.5 },
      { type: "cli.sessions", full: true, upserts: {}, removes: [], seq: 1 },
      { type: "cli.items", ref: "x", items: [] },
      { type: "cli.items", ref, items: [{ kind: "nope" }] },
      { type: "cli.items", ref, items: [], reset: "1" },
      { type: "cli.reply", opId: "", ok: true },
      { type: "cli.reply", opId: "x".repeat(65), ok: true },
      { type: "cli.reply", opId: "a", ok: "true" },
      { type: "cli.reply", opId: "a", ok: false },
      { type: "cli.reply", opId: "a", ok: false, error: { code: "mystery" } },
      { type: "cli.reply", opId: "a", ok: false, error: { code: "busy", message: "m".repeat(5000) } },
      { type: "cli.reply", opId: "a", ok: true, result: "text" },
      { type: "cli.reply", opId: "a", ok: true, result: { n: Number.POSITIVE_INFINITY } },
      { type: "cli.term.opened", sid: -1, cols: 120, rows: 36, observe: false },
      { type: "cli.term.opened", sid: 1.5, cols: 120, rows: 36, observe: false },
      { type: "cli.term.opened", sid: 0x1_0000_0000, cols: 120, rows: 36, observe: false },
      { type: "cli.term.opened", sid: 1, cols: 19, rows: 36, observe: false },
      { type: "cli.term.opened", sid: 1, cols: 120, rows: 201, observe: false },
      { type: "cli.term.opened", sid: 1, cols: 120, rows: 36, observe: "no" },
      { type: "cli.term.size", sid: 1, cols: 501, rows: 36 },
      { type: "cli.term.closed", sid: 1 },
      { type: "cli.term.closed", sid: 1, reason: "r".repeat(CLI_LIMITS.reason + 1) },
      { type: "cli.term.closed", sid: 1, reason: "x", exitCode: "0" },
      { type: "cli.term.error", sid: 1, code: "nope" },
    ]) {
      expect(parseDeviceCliMessage(bad), JSON.stringify(bad)?.slice(0, 80)).toBeNull();
    }
  });

  it("accepts ten levels of JSON containers in reply results and rejects an eleventh", () => {
    let result: Record<string, unknown> = { value: 1 };
    for (let level = 2; level <= 10; level++) result = { nested: result };
    const reply = { type: "cli.reply", opId: "a", ok: true, result };
    expect(parseDeviceCliMessage(reply)).toEqual(reply);
    expect(parseDeviceCliMessage({ ...reply, result: { nested: result } })).toBeNull();
  });

  it("caps session counts", () => {
    const rows = (n: number) => Array.from({ length: n }, (_, i) => wire({ nativeId: `s${i}` }));
    const base = { type: "cli.sessions", full: true, removes: [], seq: 1 };
    expect(parseDeviceCliMessage({ ...base, upserts: rows(MAX_SESSIONS) })).not.toBeNull();
    expect(parseDeviceCliMessage({ ...base, upserts: rows(MAX_SESSIONS + 1) })).toBeNull();
    const removes = Array.from({ length: MAX_SESSIONS + 1 }, (_, i) => `claude:s${i}`);
    expect(parseDeviceCliMessage({ ...base, upserts: [], removes })).toBeNull();
  });

  it("drops unknown keys and never aliases the input", () => {
    const input = { type: "cli.term.size", sid: 1, cols: 100, rows: 30, junk: true };
    const parsed = parseDeviceCliMessage(input);
    expect(parsed).toEqual({ type: "cli.term.size", sid: 1, cols: 100, rows: 30 });
    const reply = { type: "cli.reply", opId: "a", ok: true, result: { x: [1] } };
    const out = parseDeviceCliMessage(reply);
    expect(out).toEqual(reply);
    expect((out as { result: object }).result).not.toBe(reply.result);
  });

  it("never throws on hostile values", () => {
    const hostile = {
      get type(): never {
        throw new Error("boom");
      },
    };
    expect(parseDeviceCliMessage(hostile)).toBeNull();
    expect(parseDeviceCliMessage(new Proxy({}, { get: () => { throw new Error("x"); } }))).toBeNull();
    expect(parseDeviceCliMessage({ type: "cli.reply", opId: "a", ok: true, result: JSON.parse('{"__proto__":{"x":1}}') })).toBeNull();
    const cyclic: Record<string, unknown> = {};
    cyclic.self = cyclic;
    expect(parseDeviceCliMessage({ type: "cli.reply", opId: "a", ok: true, result: cyclic })).toBeNull();
  });
});

describe("parseCoreCliMessage", () => {
  const ref = `codex:${UUID}`;

  it("accepts every op with its args and the deadline Core sends", () => {
    const ops: Record<CliOp, unknown> = {
      read: { ref, before: "x:1", limit: 40 },
      watch: { ref },
      unwatch: { ref },
      start: { engine: "claude", cwd: "D:\\work", cols: 120, rows: 36 },
      continue: { ref },
      send: { ref, text: "go" },
      compact: { ref, requestedAt: 12345 },
      steer: { ref, text: "补充一句，别改方向" },
      interrupt: { ref },
      answer: { id: "req-1", decision: "allow", answers: { "Which one?": "A" }, message: "ok" },
      git: { ref, action: "info" },
      dispatch_checks: { ref, items: ["git:clean", "git:pushed", "file:docs/result.md"] },
      search: { query: "部署 main", limit: 20 },
      history_image: { ref, itemId: "message", locator: `history:0:${"a".repeat(64)}` },
      attach: { ref, name: "截图.png", data: "aGk=" },
      models: { engine: "codex" },
      skills: { engine: "codex", cwd: "", ref },
      dirs: { path: "D:\\work" },
      branches: { cwd: "D:\\work" },
      archive: { ref, archived: true },
      delete: { ref },
      file: { ref, path: "docs/design/page.html", root: "D:\\work", maxBytes: 1000 },
      probe: {},
      account_upsert: { engine: "codex", name: "工作", sharedHome: true },
      account_remove: { id: "acc_1" },
      account_set_default: { id: "acc_1" },
      account_probe: { includeQuota: true },
      account_shell_scan: {},
      account_shell_import: { ids: ["0123456789abcdef01234567"] },
      account_pool_scan: {},
      auth_start: { flowId: "flow-1", accountId: "acc_1", method: "device" },
      auth_submit: { flowId: "flow-1", value: "code-123" },
      auth_cancel: { flowId: "flow-1" },
      stop_session: { ref, force: true },
      harness_status: { refresh: true },
      harness_install: { engine: "claude" },
      harness_upgrade: { engine: "codex" },
    };
    for (const op of CLI_OPS) {
      const message = { type: "cli.op", opId: "op-9", op, args: ops[op], deadlineMs: CLI_OP_TIMEOUT_MS[op] };
      expect(parseCoreCliMessage(message), op).toEqual(message);
    }
  });

  it("allows a five-minute deadline for harness upgrades only within the configured limit", () => {
    const upgrade = { type: "cli.op", opId: "op-upgrade", op: "harness_upgrade", args: { engine: "claude" }, deadlineMs: 300_000 };
    expect(parseCoreCliMessage(upgrade)).toEqual(upgrade);
    expect(parseCoreCliMessage({ ...upgrade, deadlineMs: upgrade.deadlineMs + 1 })).toBeNull();
    const status = { ...upgrade, op: "harness_status", args: {}, deadlineMs: CLI_LIMITS.deadlineMs };
    expect(parseCoreCliMessage(status)).toEqual(status);
    expect(parseCoreCliMessage({ ...status, deadlineMs: status.deadlineMs + 1 })).toBeNull();
  });

  it("accepts the stream and resync messages", () => {
    const messages = [
      { type: "cli.term.open", sid: 3, ref, cols: 120, rows: 36, observe: true },
      { type: "cli.term.resize", sid: 3, cols: 100, rows: 30 },
      { type: "cli.term.credit", sid: 3, bytes: 32_768 },
      { type: "cli.term.close", sid: 3 },
      { type: "cli.resync" },
      {
        type: "cli.team.result",
        callId: "c1",
        ok: true,
        text: "ok",
        data: {
          unread: 0,
          run: {
            id: "team_1",
            workers: [
              {
                id: "w1",
                stats: {
                  elapsedMs: 1000,
                  changes: {
                    files: 2,
                    added: 10,
                    removed: 3,
                    committed: { files: 1, added: 5, removed: 1 },
                  },
                },
              },
            ],
          },
        },
      },
    ];
    for (const message of messages) expect(parseCoreCliMessage(message), message.type).toEqual(message);
  });

  it("preserves valid status and requestId on cli.team.result and filters invalid values", () => {
    const unknownResult = {
      type: "cli.team.result",
      callId: "c-unk",
      ok: false,
      status: "unknown",
      uncertain: true,
      requestId: "req-team-unk-1",
      error: "状态未确认",
    } as const;
    expect(parseCoreCliMessage(unknownResult)).toEqual(unknownResult);
    expect(parseCoreCliMessage({ ...unknownResult, requestId: "  req-team-unk-1  " })).toEqual(unknownResult);

    const okWithReqId = {
      type: "cli.team.result",
      callId: "c-ok",
      ok: true,
      requestId: "r".repeat(CLI_LIMITS.requestId),
      text: "done",
    } as const;
    expect(parseCoreCliMessage(okWithReqId)).toEqual(okWithReqId);

    for (const badStatus of ["ok", "error", "pending", "", 123, null]) {
      const parsed = parseCoreCliMessage({ type: "cli.team.result", callId: "c-s", ok: true, status: badStatus, text: "ok" });
      expect(parsed).toEqual({ type: "cli.team.result", callId: "c-s", ok: true, text: "ok" });
      expect(parsed).not.toHaveProperty("status");
    }
    for (const badReqId of ["", "   ", "x".repeat(CLI_LIMITS.requestId + 1), 42, null, ["r"]]) {
      const parsed = parseCoreCliMessage({ type: "cli.team.result", callId: "c-r", ok: true, requestId: badReqId, text: "ok" });
      expect(parsed).toEqual({ type: "cli.team.result", callId: "c-r", ok: true, text: "ok" });
      expect(parsed).not.toHaveProperty("requestId");
    }
  });

  it("rejects invalid input", () => {
    for (const bad of [
      null,
      "cli.op",
      [],
      {},
      { type: "cli.items" },
      { type: "cli.op", opId: "a", op: "format", args: {}, deadlineMs: 1 },
      { type: "cli.op", opId: "a", op: "send", args: { ref, text: "" }, deadlineMs: 1 },
      { type: "cli.op", opId: "a", op: "send", args: "text", deadlineMs: 1 },
      { type: "cli.op", opId: "a", op: "send", args: { ref, text: "x" } },
      { type: "cli.op", opId: "a", op: "send", args: { ref, text: "x" }, deadlineMs: 0 },
      { type: "cli.op", opId: "a", op: "send", args: { ref, text: "x" }, deadlineMs: 10 ** 9 },
      { type: "cli.op", opId: "", op: "watch", args: { ref }, deadlineMs: 1 },
      { type: "cli.op", opId: "a", op: "watch", args: { ref: "bad" }, deadlineMs: 1 },
      { type: "cli.term.open", sid: 3, ref: "x", cols: 120, rows: 36, observe: true },
      { type: "cli.term.open", sid: 3, ref, cols: 120, rows: 36 },
      { type: "cli.term.resize", sid: 3, cols: 0, rows: 30 },
      { type: "cli.term.credit", sid: 3, bytes: 0 },
      { type: "cli.term.credit", sid: 3, bytes: 2 ** 30 },
      { type: "cli.term.credit", sid: 3, bytes: 1.5 },
      { type: "cli.term.close", sid: "3" },
    ]) {
      expect(parseCoreCliMessage(bad), JSON.stringify(bad)).toBeNull();
    }
  });
});

describe("parseClientMessage", () => {
  const key = `dev-1:claude:${UUID}`;

  it("accepts every browser message", () => {
    const messages = [
      { type: "sub.list" },
      { type: "sub.session", key },
      { type: "unsub.session", key },
      { type: "term.open", req: "r1", key, cols: 120, rows: 36, observe: false },
      { type: "term.resize", sid: 5, cols: 100, rows: 30 },
      { type: "term.credit", sid: 5, bytes: 32_768 },
      { type: "term.close", sid: 5 },
      { type: "ping" },
    ];
    for (const message of messages) expect(parseClientMessage(message), message.type).toEqual(message);
  });

  it("rejects invalid input", () => {
    for (const bad of [
      null,
      undefined,
      "ping",
      7,
      [],
      {},
      { type: "pong" },
      { type: "list" },
      { type: "sub.session" },
      { type: "sub.session", key: `claude:${UUID}` },
      { type: "sub.session", key: { toString: () => key } },
      { type: "sub.session", key: `a:b:claude:${UUID}` },
      { type: "term.open", req: "", key, cols: 120, rows: 36, observe: false },
      { type: "term.open", req: "r".repeat(65), key, cols: 120, rows: 36, observe: false },
      { type: "term.open", req: "r", key, cols: 10, rows: 36, observe: false },
      { type: "term.open", req: "r", key, cols: 120, rows: 36 },
      { type: "term.open", req: "r", key, cols: "120", rows: 36, observe: false },
      { type: "term.resize", sid: 5, cols: 100 },
      { type: "term.credit", sid: -5, bytes: 1 },
      { type: "term.credit", sid: 5, bytes: Number.NaN },
      { type: "term.close", sid: null },
    ]) {
      expect(parseClientMessage(bad), JSON.stringify(bad)).toBeNull();
    }
  });
});

const QUESTIONS = [
  {
    question: "Which database?",
    header: "DB",
    options: [{ label: "sqlite", description: "local file" }, { label: "postgres" }],
    multiSelect: false,
  },
];

function requestView(extra: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: "r1",
    key: `dev-1:claude:${UUID}`,
    kind: "permission",
    tool: "Bash",
    summary: "git push origin main",
    options: ["allow", "deny"],
    createdAt: 1_763_000_000_000,
    expiresAt: 1_763_000_060_000,
    ...extra,
  };
}

describe("parseCliRequestView", () => {
  it("keeps the worker binding out of browser requests", () => {
    const row = requestView({ teamBindingId: "bind-2" });
    expect(parseCliRequestView(row)).toEqual(requestView());
    expect(parseServerMessage({ type: "requests", key: row.key, requests: [row] }))
      .toEqual({ type: "requests", key: row.key, requests: [requestView()] });
  });

  it("rebuilds a view and drops unknown keys", () => {
    const parsed = parseCliRequestView({ ...requestView(), extra: 1 });
    expect(parsed).toEqual(requestView());
    expect(parseCliRequestView(requestView({ options: undefined, questions: QUESTIONS, kind: "question" }))).toEqual(
      requestView({ options: undefined, questions: QUESTIONS, kind: "question" }),
    );
  });
  it("rejects bad views", () => {
    for (const bad of [
      null,
      {},
      requestView({ id: "" }),
      requestView({ kind: "nope" }),
      requestView({ key: "x" }),
      requestView({ expiresAt: -1 }),
      requestView({ summary: "s".repeat(SUMMARY_MAX + 1) }),
      requestView({ options: Array.from({ length: CLI_LIMITS.requestOptions + 1 }, () => "a") }),
      requestView({ questions: [{ question: "q" }] }),
    ]) {
      expect(parseCliRequestView(bad), JSON.stringify(bad)?.slice(0, 60)).toBeNull();
    }
  });
});

describe("parseServerMessage", () => {
  const key = `dev-1:claude:${UUID}`;
  const device = { id: "dev-1", name: "Office PC", online: true, cliAgents: capability };

  it("accepts every server message", () => {
    const messages = [
      { type: "list", devices: [device, { ...device, id: "dev-2", online: false, cliAgents: null }], sessions: [view()] },
      { type: "list", devices: [], sessions: [] },
      { type: "list.delta", upserts: [view()], removes: [key] },
      { type: "list.delta", upserts: [], removes: [], devices: [device] },
      { type: "items", key, items: ALL_ITEMS },
      { type: "items", key, items: [], reset: true, more: true },
      { type: "term.opened", req: "r1", sid: 9, cols: 120, rows: 36, observe: true },
      { type: "term.size", sid: 9, cols: 100, rows: 30 },
      { type: "term.closed", sid: 9, reason: "exited" },
      { type: "error", code: "open_elsewhere" },
      { type: "error", code: "busy", req: "r1", message: "later" },
      { type: "summary", waiting: 2, running: 0 },
      { type: "summary", waiting: 2, running: 1, paused: true },
      { type: "attention", needsYou: 0, unread: 0, sessions: [
        { key, phase: "idle", since: 123, counted: false, rank: 40, pendingResult: true },
      ] },
      { type: "attention", needsYou: 0, unread: 1, sessions: [
        { key, phase: "asked", since: 123, counted: false, rank: 15,
          dispatch: { id: "d1", botId: "b1", title: "审查", status: "running", reworkCount: 0, doneWhen: ["git:clean"] } },
      ] },
      { type: "summary", waiting: 0, running: 0, paused: false },
      { type: "requests", key, requests: [] },
      { type: "requests", key, requests: [requestView(), requestView({ id: "r2", kind: "question", questions: QUESTIONS })] },
      { type: "request.resolved", key, id: "r1", by: "terminal" },
      { type: "pong" },
    ];
    for (const message of messages) expect(parseServerMessage(message), message.type).toEqual(message);
  });

  it("closes legacy Bot dispatches without creating unread results or dropping session requests", () => {
    const view = { key, phase: "reviewing", since: 123, rank: 32, counted: false };
    const dispatch = { id: "d1", botId: "b1", title: "修复登录", status: "reviewing", reworkCount: 105, doneWhen: [] };
    const parsed = parseServerMessage({ type: "attention", needsYou: 1, unread: 0, sessions: [
      { ...view, dispatch },
      { ...view, turnReason: "error" },
      { ...view, dispatch: { ...dispatch, resultReason: "interrupted" } },
      { ...view, phase: "dispatched", dispatch: { ...dispatch, status: "accepted" } },
      { ...view, phase: "dispatched", dispatch: { ...dispatch, status: "failed" } },
      { ...view, phase: "needs_you", rank: 10, counted: true, dispatch: { ...dispatch, status: "completed" } },
      { ...view, phase: "dispatched", rank: 31, dispatch: { ...dispatch, status: "running" } },
    ] });
    expect(parsed?.type).toBe("attention");
    if (parsed?.type !== "attention") return;
    expect(parsed.sessions.map(s => s.phase)).toEqual(["completed", "failed", "cancelled", "completed", "failed", "needs_you", "dispatched"]);
    expect(parsed.sessions.slice(0, 6).every(s => !s.dispatch)).toBe(true);
    expect(parsed.sessions.slice(0, 5).every(s => !s.counted && s.rank === 40)).toBe(true);
    expect(parsed.sessions[5].counted).toBe(true);
    expect(parsed.sessions[6].dispatch?.reworkCount).toBe(105);
  });

  it("keeps a valid session permission mode and drops an unknown one without dropping the row", () => {
    const valid = parseServerMessage({ type: "list", devices: [], sessions: [{ ...view(), permissions: "plan" }] });
    expect(valid).toEqual({ type: "list", devices: [], sessions: [{ ...view(), permissions: "plan" }] });
    const unknown = parseServerMessage({ type: "list", devices: [], sessions: [{ ...view(), permissions: "future-mode" }] });
    expect(unknown).toEqual({ type: "list", devices: [], sessions: [view()] });
  });

  it("rejects invalid input", () => {
    for (const bad of [
      null,
      "pong",
      [],
      {},
      { type: "ping" },
      { type: "list", devices: [], sessions: [{ ...view(), key: "x" }] },
      { type: "list", devices: [{ ...device, id: "a:b" }], sessions: [] },
      { type: "list", devices: [{ ...device, cliAgents: undefined }], sessions: [] },
      { type: "list", devices: [{ ...device, cliAgents: { ...capability, version: 2 } }], sessions: [] },
      { type: "list", devices: [device] },
      { type: "list", devices: Array.from({ length: CLI_LIMITS.devices + 1 }, () => device), sessions: [] },
      { type: "list.delta", upserts: [], removes: ["not-a-key"] },
      { type: "list.delta", upserts: [wire()], removes: [] },
      { type: "list.delta", upserts: [], removes: [], devices: "x" },
      { type: "items", key: "x", items: [] },
      { type: "items", key, items: [{ kind: "tool" }] },
      { type: "term.opened", sid: 9, cols: 120, rows: 36, observe: true },
      { type: "term.size", sid: 9, cols: 120 },
      { type: "term.closed", sid: 9 },
      { type: "error", code: "oops" },
      { type: "error", code: "busy", req: "" },
      { type: "error" },
      { type: "summary", waiting: -1, running: 0 },
      { type: "summary", waiting: 1.5, running: 0 },
      { type: "summary", waiting: "1", running: 0 },
      { type: "summary", waiting: 0, running: 0, paused: "yes" },
      { type: "attention", needsYou: 0, unread: 0, sessions: [
        { key, phase: "idle", since: 123, counted: false, rank: 40, pendingResult: "yes" },
      ] },
      { type: "requests", key: "x", requests: [] },
      { type: "requests", key },
      { type: "requests", key, requests: [{ ...requestView(), key: "dev-2:claude:other" }] },
      { type: "requests", key, requests: [{ ...requestView(), kind: "other" }] },
      { type: "requests", key, requests: Array.from({ length: CLI_LIMITS.requestsPerSession + 1 }, () => requestView()) },
      { type: "request.resolved", key, id: "r1", by: "nobody" },
      { type: "request.resolved", key, id: "", by: "gone" },
      { type: "request.resolved", id: "r1", by: "gone" },
    ]) {
      expect(parseServerMessage(bad), JSON.stringify(bad)?.slice(0, 80)).toBeNull();
    }
  });

  it("rejects an oversize session list", () => {
    const sessions = Array.from({ length: CLI_LIMITS.listSessions + 1 }, (_, i) =>
      view({ nativeId: `s${i}`, key: `dev-1:claude:s${i}` }),
    );
    expect(parseServerMessage({ type: "list", devices: [], sessions })).toBeNull();
  });
});

describe("answer op", () => {
  it("parses args strictly", () => {
    expect(parseCliOpArgs("answer", { id: "r1", decision: "deny" })).toEqual({ id: "r1", decision: "deny" });
    expect(parseCliOpArgs("answer", { id: "r1", decision: "allow", answers: { Q: "A" }, extra: 1 })).toEqual({
      id: "r1",
      decision: "allow",
      answers: { Q: "A" },
    });
    for (const bad of [
      {},
      { id: "r1" },
      { id: "", decision: "allow" },
      { id: "r1", decision: "maybe" },
      { id: "r1", decision: "allow", answers: { Q: 1 } },
      { id: "r1", decision: "allow", answers: "x" },
      { id: "r1", decision: "allow", answers: JSON.parse('{"__proto__":"x"}') },
      { id: "r1", decision: "allow", message: "m".repeat(CLI_LIMITS.answerMessage + 1) },
      { id: "r".repeat(CLI_LIMITS.requestId + 1), decision: "allow" },
    ]) {
      expect(parseCliOpArgs("answer", bad), JSON.stringify(bad)?.slice(0, 60)).toBeNull();
    }
  });
  it("parses the result", () => {
    expect(parseCliOpResult("answer", { outcome: "answered" })).toEqual({ outcome: "answered" });
    expect(parseCliOpResult("answer", {})).toEqual({ outcome: "ok" });
    expect(parseCliOpResult("answer", { outcome: 3 })).toBeNull();
  });
});

describe("cli.turn and cli.request", () => {
  const ref = `claude:${UUID}`;
  const request = {
    type: "cli.request",
    ref,
    id: "r1",
    kind: "permission",
    tool: "Bash",
    summary: "rm -rf build",
    options: ["allow", "deny"],
    expiresAt: 1_763_000_060_000,
  };

  it("preserves only valid top-level worker bindings on device requests", () => {
    const approval = { ...request, ref: cliRef("codex", UUID) };
    const bound = { ...approval, teamBindingId: "bind-2" };
    expect(parseDeviceCliMessage(bound)).toEqual(bound);
    expect(parseDeviceCliMessage({ ...approval, teamBindingId: undefined })).toStrictEqual(approval);
    for (const teamBindingId of [null, true, 1, {}, ["bind"], "", " ", "a b", "x\n", "x".repeat(129)]) {
      expect(parseDeviceCliMessage({ ...approval, teamBindingId })).toBeNull();
    }
  });

  it("accepts the new device messages", () => {
    const messages = [
      { type: "cli.turn", ref, turn: 3, endedAt: 1_763_000_000_000, reason: "end" },
      { type: "cli.turn", ref, turn: 4, endedAt: 1_763_000_000_000, reason: "error", error: "rate limit, resets 5pm" },
      { type: "cli.turn", ref, turn: 5, endedAt: 1_763_000_000_000, reason: "interrupted" },
      request,
      { ...request, id: "r2", kind: "question", options: undefined, questions: QUESTIONS },
      { type: "cli.request.resolved", id: "r1", by: "terminal" },
      { type: "cli.request.resolved", id: "r1", by: "gone" },
    ];
    for (const message of messages) {
      const expected = JSON.parse(JSON.stringify(message));
      expect(parseDeviceCliMessage(message), JSON.stringify(message).slice(0, 60)).toEqual(expected);
    }
  });

  it("drops unknown keys", () => {
    expect(parseDeviceCliMessage({ ...request, extra: 1, options: undefined })).toEqual({
      type: "cli.request",
      ref,
      id: "r1",
      kind: "permission",
      tool: "Bash",
      summary: "rm -rf build",
      expiresAt: 1_763_000_060_000,
    });
  });

  it("rejects bad turns and requests", () => {
    for (const bad of [
      { type: "cli.turn", ref, turn: -1, endedAt: 1, reason: "end" },
      { type: "cli.turn", ref, turn: 1, endedAt: 1, reason: "crash" },
      { type: "cli.turn", ref, turn: 1, reason: "end" },
      { type: "cli.turn", ref: "x", turn: 1, endedAt: 1, reason: "end" },
      { type: "cli.turn", ref, turn: 1, endedAt: 1, reason: "error", error: "e".repeat(CLI_LIMITS.turnError + 1) },
      { ...request, ref: "nope" },
      { ...request, kind: "other" },
      { ...request, id: "" },
      { ...request, expiresAt: "soon" },
      { ...request, options: "allow" },
      { ...request, options: [1] },
      { ...request, questions: [{ question: "q", options: [{ label: 1 }] }] },
      { ...request, questions: Array.from({ length: CLI_LIMITS.requestQuestions + 1 }, () => QUESTIONS[0]) },
      { type: "cli.request.resolved", id: "r1", by: "someone" },
      { type: "cli.request.resolved", by: "gone" },
    ]) {
      expect(parseDeviceCliMessage(bad), JSON.stringify(bad)?.slice(0, 70)).toBeNull();
    }
  });
});

describe("launch options", () => {
  const ref = `codex:${UUID}`;
  it("lists the efforts and suggested models of each engine", () => {
    expect(CLI_EFFORTS.claude).toEqual(["low", "medium", "high", "xhigh", "max"]);
    expect(CLI_EFFORTS.codex).toEqual(expect.arrayContaining(["minimal", "low", "medium", "high", "xhigh", "max", "ultra"]));
    expect(CLI_EFFORTS.zcode).toEqual(expect.arrayContaining(["minimal", "low", "medium", "high", "xhigh", "max", "ultra"]));
    expect(CLI_MODELS.claude.map((m) => m.id)).toEqual(["fable", "opus", "sonnet", "haiku"]);
    expect(CLI_MODELS.codex[0]).toEqual({ id: "gpt-6.2-sol", label: "gpt-6.2-sol" });
    expect(CLI_MODELS.zcode).toEqual([]);
    for (const engine of ["claude", "codex"] as const) for (const model of CLI_MODELS[engine]) expect(isCliModel(model.id)).toBe(true);
  });
  it("accepts model names and an engine's own efforts only", () => {
    for (const ok of ["opus", "opus[1m]", "claude-opus-5-5", "gpt-6.2-sol", "us.anthropic.x:1", "account:bigmodel-individual-coding-plan/GLM-5.3", "x".repeat(120)]) expect(isCliModel(ok), ok).toBe(true);
    for (const bad of ["", "-m", "has space", "a;b", "a\"b", "x".repeat(201), 5]) expect(isCliModel(bad), String(bad)).toBe(false);
    expect(isCliEffort("claude", "max")).toBe(true);
    expect(isCliEffort("claude", "ultra")).toBe(false);
    expect(isCliEffort("codex", "ultra")).toBe(true);
    expect(isCliEffort("zcode", "low")).toBe(true);
    expect(isCliEffort("zcode", "turbo")).toBe(false);
  });
  it("parses provider/plan metadata in model catalogs, groups plans before APIs, and disambiguates duplicate labels", () => {
    const parsed = parseCliModelCatalog({
      current: "account:bigmodel-start-plan/GLM-5.3-Flash",
      currentEffort: "max",
      models: [
        { id: "06d54a34-df54-4b8a-a434-e5e9504b9be6/glm-5.3", label: "GLM-5.3", description: "智谱", provider: "06d54a34-df54-4b8a-a434-e5e9504b9be6", providerLabel: "智谱", providerBadge: "API", providerKind: "api", efforts: ["high"] },
        { id: "account:bigmodel-individual-coding-plan/GLM-5.3", label: "GLM-5.3", description: "BigModel", provider: "account:bigmodel-individual-coding-plan", providerLabel: "BigModel", providerBadge: "个人", providerKind: "plan", efforts: ["high", "max"] },
        { id: "account:bigmodel-team-coding-plan/GLM-5.3", label: "GLM-5.3", description: "BigModel", provider: "account:bigmodel-team-coding-plan", providerLabel: "BigModel", providerBadge: "团队", providerKind: "plan", efforts: ["high", "max"] },
        { id: "account:bigmodel-start-plan/GLM-5.3-Flash", label: "GLM-5.3-Flash", description: "Start Plan", provider: "account:bigmodel-start-plan", providerLabel: "Start Plan", providerBadge: "免费", providerKind: "plan", efforts: ["low", "max"] },
      ],
    });
    expect(parsed?.currentEffort).toBe("max");
    const groups = cliModelProviderGroups(parsed!.models);
    expect(groups.map((g) => [g.id, g.label, g.badge, g.kind])).toEqual([
      ["account:bigmodel-individual-coding-plan", "BigModel", "个人", "plan"],
      ["account:bigmodel-team-coding-plan", "BigModel", "团队", "plan"],
      ["account:bigmodel-start-plan", "Start Plan", "免费", "plan"],
      ["06d54a34-df54-4b8a-a434-e5e9504b9be6", "智谱", "API", "api"],
    ]);
    expect(cliModelDisplayLabel(parsed!.models, "account:bigmodel-start-plan/GLM-5.3-Flash")).toBe("GLM-5.3-Flash");
    expect(cliModelDisplayLabel(parsed!.models, "06d54a34-df54-4b8a-a434-e5e9504b9be6/glm-5.3")).toBe("智谱 · GLM-5.3");
    expect(cliModelDisplayLabel(parsed!.models, "account:bigmodel-individual-coding-plan/GLM-5.3")).toBe("BigModel 个人 · GLM-5.3");
    expect(cliModelDisplayLabel(parsed!.models, "account:bigmodel-team-coding-plan/GLM-5.3")).toBe("BigModel 团队 · GLM-5.3");
    expect(cliModelDisplayLabel([], "account:bigmodel-start-plan/GLM-5.3-Flash")).toBe("Start Plan · GLM-5.3-Flash");
  });
  it("carries model and effort on start and continue, and rejects what the engine lacks", () => {
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", model: "opus", effort: "xhigh" })).toEqual({ engine: "claude", cwd: "/x", model: "opus", effort: "xhigh" });
    expect(parseCliOpArgs("continue", { ref, model: "gpt-6.2-sol", effort: "minimal" })).toEqual({ ref, model: "gpt-6.2-sol", effort: "minimal" });
    expect(parseCliOpArgs("continue", { ref })).toEqual({ ref });
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", effort: "ultra" })).toBeNull();
    expect(parseCliOpArgs("start", { engine: "zcode", cwd: "/x", model: "magpie/zcode/GLM-5.3-Flash", effort: "low" })).toEqual({ engine: "zcode", cwd: "/x", model: "magpie/zcode/GLM-5.3-Flash", effort: "low" });
    expect(parseCliOpArgs("start", { engine: "zcode", cwd: "/x", effort: "turbo" })).toBeNull();
    expect(parseCliOpArgs("start", { engine: "claude", cwd: "/x", model: "--dangerously" })).toBeNull();
    expect(parseCliOpArgs("continue", { ref: `claude:${UUID}`, effort: "ultra" })).toBeNull();
  });
});

describe("features", () => {
  it("parses the feature list, drops names it does not know and stays valid without one", () => {
    expect(parseCliAgentsCapability(capability)).not.toHaveProperty("features");
    expect(parseCliAgentsCapability({ ...capability, features: ["search", "attach", "search", "teleport"] })?.features).toEqual(["search", "attach"]);
    expect(parseCliAgentsCapability({ ...capability, features: "search" })).toBeNull();
    const combined = ["accounts", "forkAt", "dispatchChecks", "team", "teamResumeV1"];
    expect(parseCliAgentsCapability({ ...capability, features: combined })?.features).toEqual(combined);
    expect(parseCliAgentsCapability({ ...capability, features: [1] })).toBeNull();
    const parsed = parseCliAgentsCapability({ ...capability, features: ["launchOptions"] });
    expect(hasCliFeature(parsed, "launchOptions")).toBe(true);
    expect(hasCliFeature(parsed, "search")).toBe(false);
    expect(hasCliFeature(null, "search")).toBe(false);
    expect(CLI_OUTDATED_TEXT).toBe("电脑端版本过旧，升级后可用");
  });
});

describe("search and attach ops", () => {
  const ref = `claude:${UUID}`;
  it("bounds the query and the limit", () => {
    expect(parseCliOpArgs("search", { query: "foo bar" })).toEqual({ query: "foo bar" });
    expect(parseCliOpArgs("search", { query: "foo", limit: 100 })).toEqual({ query: "foo", limit: 100 });
    for (const bad of [{ query: "" }, { query: "   " }, { query: "x".repeat(201) }, { query: "x", limit: 0 }, { query: "x", limit: 101 }, { query: 5 }]) {
      expect(parseCliOpArgs("search", bad), JSON.stringify(bad).slice(0, 80)).toBeNull();
    }
    expect(parseCliOpResult("search", { hits: [{ ref, snippet: "…found it…" }] })).toEqual({ hits: [{ ref, snippet: "…found it…" }] });
    expect(parseCliOpResult("search", { hits: [{ ref: "nope", snippet: "" }] })).toBeNull();
    expect(parseCliOpResult("search", { hits: Array.from({ length: 101 }, () => ({ ref, snippet: "" })) })).toBeNull();
  });
  it("takes canonical base64 up to the attachment cap", () => {
    expect(base64DecodedLength("")).toBe(0);
    expect(base64DecodedLength("aGk=")).toBe(2);
    expect(base64DecodedLength("aGk")).toBe(-1);
    expect(base64DecodedLength("a$k=")).toBe(-1);
    const download = {
      url: `https://fixture.oss-cn-beijing.aliyuncs.com/nexbot/attachments/v1/${"1".repeat(64)}/${UUID}.enc?OSSAccessKeyId=fixture&Expires=1999999999&Signature=sig`,
      size: 2048, fileKey: "A".repeat(43) + "=", etag: '"v1"',
    };
    const args = { ref, name: "file.txt", download };
    expect(parseCliOpArgs("attach", args)).toEqual(args);
    expect(parseCliOpArgs("attach", { ...args, data: "aGk=" })).toBeNull();
    for (const patch of [{ url: "https://other.invalid/x" }, { size: -1 }, { size: 8388609 }, { etag: "*" }, { fileKey: "raw" }]) {
      expect(parseCliOpArgs("attach", { ...args, download: { ...download, ...patch } })).toBeNull();
    }
    expect(parseCliOpArgs("attach", { ref, name: "a.png", data: "aGk=" })).toEqual({ ref, name: "a.png", data: "aGk=" });
    expect(parseCliOpArgs("attach", { ref, name: "", data: "aGk=" })).toBeNull();
    expect(parseCliOpArgs("attach", { ref, name: "x".repeat(201), data: "aGk=" })).toBeNull();
    expect(parseCliOpArgs("attach", { ref, name: "a", data: "not base64!" })).toBeNull();
    const full = "A".repeat(Math.ceil(CLI_ATTACH_MAX_BYTES / 3) * 4);
    expect(parseCliOpArgs("attach", { ref, name: "a", data: full })).not.toBeNull();
    expect(parseCliOpArgs("attach", { ref, name: "a", data: full + "AAAA" })).toBeNull();
    // the largest attach message fits in what the executor's link accepts
    expect(JSON.stringify({ type: "cli.op", opId: "x".repeat(64), op: "attach", args: { ref, name: "x".repeat(200), data: full }, deadlineMs: 20_000 }).length).toBeLessThan(CLI_LINK_FRAME_MAX);
    expect(parseCliOpResult("attach", { path: "/tmp/nexbot-attachments/x/a.png" })).toEqual({ path: "/tmp/nexbot-attachments/x/a.png" });
    expect(parseCliOpResult("attach", { path: "C:\\Temp\\a.png" })).toEqual({ path: "C:\\Temp\\a.png" });
    expect(parseCliOpResult("attach", { path: "relative.png" })).toBeNull();
  });
});

describe("records and permission modes", () => {
  it("knows both lines Claude Code records for a stopped turn, and nothing the user wrote", () => {
    expect(isInterruptRecord("[Request interrupted by user]")).toBe(true);
    expect(isInterruptRecord(" [Request interrupted by user for tool use]\n")).toBe(true);
    expect(isInterruptRecord("[Request interrupted by user] then this")).toBe(false);
    expect(isInterruptRecord("workpace")).toBe(false);
  });

  it("offers each CLI its own permission modes, and an older executor only full access and asking", () => {
    expect(cliPermissionModes("claude")).toEqual(["plan", "ask", "edits", "full"]);
    expect(cliPermissionModes("codex")).toEqual(["readonly", "ask", "full"]);
    expect(cliPermissionModes("agy")).toEqual(["ask", "edits", "full"]);
    expect(cliPermissionModes("zcode")).toEqual(["plan", "ask", "edits", "full"]);
    expect(cliPermissionModes("zcode", ["permissions"])).toEqual(["ask", "full"]);
    expect(cliPermissionModes("claude", ["permissions"])).toEqual(["ask", "full"]);
    expect(cliPermissionModes("claude", [])).toEqual([]);
    expect(cliPermissionLabel("codex", "ask")).toBe("默认");
    expect(cliPermissionLabel("claude", "plan")).toBe("计划模式");
  });
});

describe("sent paste ranges", () => {
  it("accepts UTF-16 ranges and leaves the full text visible for invalid metadata", () => {
    const text = "🙂\n\n正文";
    const item = { id: "a", kind: "user", ts: 1, text };
    const pasteRanges = [{ start: 0, length: 2 }];
    expect(parseCliItem({ ...item, pasteRanges })).toEqual({ ...item, pasteRanges });
    expect(splitCliPastes(text, pasteRanges)).toEqual({ text: "正文", pastes: ["🙂"] });
    for (const bad of [[{ start: 1, length: 2 }], [...pasteRanges, ...pasteRanges], [{ start: 2, length: 100 }]]) {
      expect(parseCliItem({ ...item, pasteRanges: bad })).toEqual(item);
      expect(splitCliPastes(text, bad)).toEqual({ text, pastes: [] });
    }
  });
});

describe("parseSentAnnotations", () => {
  it("extracts one or more serialized annotations and leaves plain text and side-chat quotes alone", () => {
    expect(parseSentAnnotations("普通消息")).toEqual({ text: "普通消息", annotations: [] });
    expect(parseSentAnnotations("引用「某段代码」\n\n这是什么意思？")).toEqual({
      text: "引用「某段代码」\n\n这是什么意思？",
      annotations: [],
    });

    const twoOnly = "引用「端客户端预览版已发布，」\n注释：注释\n\n引用「录验收、Android CI 均已通过。手机」\n注释：222";
    expect(parseSentAnnotations(twoOnly)).toEqual({
      text: "",
      annotations: [
        { quote: "端客户端预览版已发布，", body: "注释" },
        { quote: "录验收、Android CI 均已通过。手机", body: "222" },
      ],
    });
    expect(summarizeUserMessage(twoOnly)).toBe("2 条注释");

    const mixed = "请按注释修改\n\n引用「第一行\n第二行」\n注释：改成简洁文案\n\n附件：a.txt\n/tmp/a.txt";
    expect(parseSentAnnotations(mixed)).toEqual({
      text: "请按注释修改\n\n附件：a.txt\n/tmp/a.txt",
      annotations: [{ quote: "第一行\n第二行", body: "改成简洁文案" }],
    });
    expect(summarizeUserMessage("请按注释修改\n\n引用「foo」\n注释：bar")).toBe("请按注释修改 · 1 条注释");
  });
});

describe("parseLeadingMemoryContext", () => {
  it("extracts leading recalled memory context, deduplicates identical title/snippet, and cleans summarizeUserMessage", () => {
    const raw = `<nexbot-memory-context>
## NexBot 自动召回记忆（nex_bot）
- [decision] 「进行中」状态应使用亮绿色。：「进行中」状态应使用亮绿色。
- [rule] 提交只做静态检查：严禁在此阶段构建或打包。
- [知识库:cli-render] 渲染管线：先剥离记忆再渲染气泡
</nexbot-memory-context>

1、设备在线标识应该是亮绿色；2、bot输入框支持直接粘贴图片或者其他文件`;
    const parsed = parseLeadingMemoryContext(raw);
    expect(parsed.text).toBe("1、设备在线标识应该是亮绿色；2、bot输入框支持直接粘贴图片或者其他文件");
    expect(parsed.memory).toMatchObject({
      mode: "recall",
      heading: "自动召回记忆",
      project: "nex_bot",
      items: [
        { kind: "decision", kindLabel: "决策", title: "「进行中」状态应使用亮绿色。", snippet: "" },
        { kind: "rule", kindLabel: "规范", title: "提交只做静态检查", snippet: "严禁在此阶段构建或打包。" },
        { kind: "kb", kindLabel: "知识库", kbSlug: "cli-render", title: "渲染管线", snippet: "先剥离记忆再渲染气泡" },
      ],
    });
    expect(summarizeUserMessage(raw)).toBe("1、设备在线标识应该是亮绿色；2、bot输入框支持直接粘贴图片或者其他文件");
  });

  it("supports index summary mode, escaped closing tags, pasted_content wrapper, and leaves mid-text mentions untouched", () => {
    const wrapped = `<pasted_content id="1"><nexbot-memory-context>
## NexBot 项目记忆摘要（nex_bot）
- [observation] 含转义标签：内部含 <\\/nexbot-memory-context> 文本
</nexbot-memory-context>

真正的问题</pasted_content>`;
    const parsed = parseLeadingMemoryContext(wrapped);
    expect(parsed.text).toBe("真正的问题");
    expect(parsed.memory).toMatchObject({
      mode: "index",
      heading: "项目记忆摘要",
      project: "nex_bot",
      items: [
        { kind: "observation", kindLabel: "观察", title: "含转义标签", snippet: "内部含 </nexbot-memory-context> 文本" },
      ],
    });
    expect(stripLeadingMemoryContext("这里提到了 <nexbot-memory-context> 标签")).toBe("这里提到了 <nexbot-memory-context> 标签");
    expect(parseLeadingMemoryContext("这里提到了 <nexbot-memory-context> 标签").memory).toBeNull();
  });
});

describe("regeneration target", () => {
  const prompt = { kind: "user", id: "u", text: "问题", turnId: "t", ts: 1,
    turnInfo: { state: "running", startedAt: 1, revision: "v1", hasDetails: true } } as const;
  const reply = { kind: "assistant", id: "a", turnId: "t", ts: 2, text: "部分回复" } as const;
  it("allows partial output, but never an idle session, a final answer or a superseded prompt", () => {
    expect(cliRegenerationTarget([prompt, reply], true)).toBe(prompt);
    expect(cliRegenerationTarget([prompt], false)).toBeUndefined();
    expect(cliRegenerationTarget([prompt, { ...reply, replyPhase: "final" }], true)).toBeUndefined();
    expect(cliRegenerationTarget([prompt, { ...reply, turnId: "next" }], true)).toBeUndefined();
    expect(cliRegenerationTarget([prompt, { ...prompt, id: "new" }], true)?.id).toBe("new");
    expect(cliRegenerationTarget([prompt, { ...prompt, id: "queued", queued: true }], true)).toBe(prompt);
    expect(cliRegenerationTarget([prompt, { ...prompt, id: "stop", text: "[Request interrupted by user]" }], true)).toBeUndefined();
    expect(cliRegenerationTarget([{ ...prompt, text: "[NexAgent 主会话消息] 来自另一会话" }], true)).toBeUndefined();
  });
  it.each(["ended", "aborted", "failed"] as const)("honors %s before the session status catches up", state => {
    expect(cliRegenerationTarget([{ ...prompt, turnInfo: { ...prompt.turnInfo, state } }, reply], true)).toBeUndefined();
  });
});
