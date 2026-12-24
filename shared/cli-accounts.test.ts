import { describe, expect, it } from "vitest";
import {
  CLI_LIMITS,
  cliApiBaseUrl,
  defaultCliAccountId,
  isCliAccountEngine,
  isCliAccountId,
  parseCliAccountApi,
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

  it("accepts an endpoint and key on the way in and never passes a key on", () => {
    const api = { baseUrl: "https://api.example.com/anthropic/", key: " sk-1 ", model: "glm-5" };
    expect(parseCliAccountUpsertInput({ engine: "claude", name: "GLM", api, team: true })).toEqual({
      engine: "claude", name: "GLM", api: { baseUrl: "https://api.example.com/anthropic", key: "sk-1", model: "glm-5" }, team: true,
    });
    for (const bad of [
      { ...api, baseUrl: "ftp://x" }, { ...api, baseUrl: "https://u:p@x.com" }, { ...api, baseUrl: "https://x.com?k=1" },
      { ...api, baseUrl: "https://x.com/a&whoami" }, { ...api, baseUrl: "https://x.com/a|b" },
      { ...api, baseUrl: "https://x.com/a%PATH%" }, { ...api, baseUrl: "https://x.com/a^b" },
      { ...api, baseUrl: "https://x.com/a!b" }, { ...api, baseUrl: 'https://x.com/a"b' },
      { ...api, key: "sk 1" }, { ...api, key: "sk-1\nx: y" },
      { ...api, model: "a b" }, { ...api, model: "-m" }, { ...api, model: "glm;whoami" }, { ...api, model: "glm&calc" },
    ]) expect(parseCliAccountUpsertInput({ engine: "claude", name: "GLM", api: bad })).toBeNull();
    expect(parseCliAccountUpsertInput({ engine: "claude", name: "GLM", api: { baseUrl: "https://api.example.com", key: "sk-1", model: "" } })).toEqual({
      engine: "claude", name: "GLM", api: { baseUrl: "https://api.example.com", key: "sk-1", model: "" },
    });
    expect(parseCliAccountUpsertInput({ engine: "claude", name: "GLM", api: { baseUrl: "http://[::1]:8080/v1/", key: "sk-1", model: "opus[1m]" } })).toEqual({
      engine: "claude", name: "GLM", api: { baseUrl: "http://[::1]:8080/v1", key: "sk-1", model: "opus[1m]" },
    });
    expect(cliApiBaseUrl("http://127.0.0.1:8080/v1/")).toBe("http://127.0.0.1:8080/v1");
    expect(cliApiBaseUrl("https://api.example.com/a<>b")).toBeNull();
    expect(parseCliAccountUpsertInput({ engine: "agy", name: "GLM", api })).toBeNull();

    const view = { id: "acc_1", engine: "claude", name: "GLM", builtIn: false, isDefault: false, sharedHome: false, continuationKey: "k", dirLabel: "", status: "ok" };
    expect(parseCliAccountView({ ...view, team: false, api: { ...api, keyHint: "abcd" } })).toEqual({
      ...view, api: { baseUrl: "https://api.example.com/anthropic", keyHint: "abcd", model: "glm-5" },
    });
    expect(parseCliAccountApi({ baseUrl: "https://api.example.com", keyHint: "abcd", model: "-bad" })).toBeNull();
    expect(parseCliAccountView({ ...view, api: { baseUrl: "https://api.example.com", keyHint: "abcd", model: "bad;model" } })).toBeNull();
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
