import { describe, expect, it } from "vitest";
import type { CliRequestView } from "../../shared/cli-agents";
import { requestChoices, requestDetail, requestTitle } from "./bot-collaborations";

const ask = (header: string, question: string, options: string[]) => ({
  id: "r", key: "d:claude:s", kind: "question", tool: "TerminalPrompt", summary: "", createdAt: 1, expiresAt: 2,
  questions: [{ header, question, options: options.map((label) => ({ label })), multiSelect: false }],
}) as unknown as CliRequestView;

describe("answering in the card", () => {
  it("never fills the button that backs out of a folder dialog", () => {
    const claude = ask("目录信任", "Trust this folder?\n/private/tmp/repo\nFiles here can run code without asking.", ["No, exit", "Yes, I trust this folder"]);
    expect(requestTitle(claude)).toBe("信任这个文件夹吗？");
    expect(requestDetail(claude)).toBe("/private/tmp/repo");
    expect(requestChoices(claude)?.map((choice) => [choice.label, choice.primary])).toEqual([["不信任", false], ["信任", true]]);
    expect(requestChoices(claude)?.[1].answers).toEqual({ [claude.questions![0].question]: "Yes, I trust this folder" });
    const codex = ask("目录信任", "Trust this folder?", ["Trust and continue", "Back to Agent Command Center"]);
    expect(requestChoices(codex)?.map((choice) => [choice.label, choice.primary])).toEqual([["信任", true], ["不信任", false]]);
  });
  it("keeps an Agent's own options as they are", () => {
    const own = ask("", "超限返回 429 还是排队？", ["直接返回 429", "短时排队"]);
    expect(requestTitle(own)).toBe("超限返回 429 还是排队？");
    expect(requestDetail(own)).toBeUndefined();
    expect(requestChoices(own)?.map((choice) => choice.primary)).toEqual([true, false]);
  });
});
