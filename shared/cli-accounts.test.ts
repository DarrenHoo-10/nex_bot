import { describe, expect, it } from "vitest";
import {
  CLI_LIMITS,
  defaultCliAccountId,
  isCliAccountEngine,
  isCliAccountId,
  parseCliAccountUpsertInput,
  parseCliAccountView,
  parseCliAuthStartInput,
  parseCliAuthSubmitInput,
  parseServerMessage,
} from "./cli-agents.ts";

describe("cli-accounts protocol contracts", () => {
  it("validates account engines and ids", () => {
    expect(isCliAccountEngine("codex")).toBe(true);
    expect(isCliAccountEngine("claude")).toBe(true);
    expect(isCliAccountEngine("agy")).toBe(true);
    expect(isCliAccountEngine("zcode")).toBe(false);

    expect(isCliAccountId(defaultCliAccountId("codex"))).toBe(true);
    expect(isCliAccountId("acc_abc123")).toBe(true);
    expect(isCliAccountId("")).toBe(false);
    expect(isCliAccountId("../bad")).toBe(false);
    expect(isCliAccountId("a".repeat(129))).toBe(false);
  });

  it("parses upsert, auth start, and auth submit payloads strictly", () => {
    expect(parseCliAccountUpsertInput({ engine: "claude", name: "  Work  " })).toEqual({
      engine: "claude",
      name: "Work",
    });
    expect(parseCliAccountUpsertInput({ engine: "claude", name: "   " })).toBeNull();
    expect(parseCliAccountUpsertInput({ engine: "zcode", name: "Work" })).toBeNull();
    expect(parseCliAccountUpsertInput({ engine: "codex", name: "Work", sharedHome: "yes" })).toBeNull();

    expect(parseCliAuthStartInput({ flowId: "f1", accountId: "acc_1", method: "oauth", claudeType: "sub" })).toEqual({
      flowId: "f1",
      accountId: "acc_1",
      method: "oauth",
      claudeType: "sub",
    });
    expect(parseCliAuthStartInput({ flowId: "f1", accountId: "acc_1", method: "oauth", claudeType: "other" })).toBeNull();

    expect(parseCliAuthSubmitInput({ flowId: "f1", value: "  code-123  " })).toEqual({
      flowId: "f1",
      value: "code-123",
    });
    expect(parseCliAuthSubmitInput({ flowId: "f1", value: "   " })).toBeNull();
  });

  it("parses account views and clamps weekly quota ranges", () => {
    const valid = parseCliAccountView({
      id: "acc_1",
      engine: "codex",
      name: "Work",
      builtIn: false,
      isDefault: false,
      sharedHome: true,
      continuationKey: "codex:/home/u/.codex",
      dirLabel: "~/.codex-work",
      status: "ok",
      weekly: [{ usedPercent: 42.5, observedAt: 1_700_000_000_000 }],
    });
    expect(valid?.weekly?.[0]?.usedPercent).toBe(42.5);

    expect(parseCliAccountView({
      id: "acc_1",
      engine: "codex",
      name: "Work",
      builtIn: false,
      isDefault: false,
      sharedHome: true,
      continuationKey: "k",
      dirLabel: "",
      status: "ok",
      weekly: [{ usedPercent: 120, observedAt: 1 }],
    })).toBeNull();
  });

  it("accepts composite nextBefore cursors on WS items messages", () => {
    const cursor = `seg:2:${"x".repeat(CLI_LIMITS.itemId)}`;
    const parsed = parseServerMessage({
      type: "items",
      key: "dev1:claude:s1",
      items: [],
      reset: true,
      more: true,
      nextBefore: cursor,
    });
    expect(parsed).toEqual({
      type: "items",
      key: "dev1:claude:s1",
      items: [],
      reset: true,
      more: true,
      nextBefore: cursor,
    });

    const tooLong = parseServerMessage({
      type: "items",
      key: "dev1:claude:s1",
      items: [],
      nextBefore: "x".repeat(CLI_LIMITS.itemId + 33),
    });
    expect(tooLong).toBeNull();
  });
});
