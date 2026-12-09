import { describe, expect, it } from "vitest";
import type { DeviceCliMessage } from "../../../shared/cli-agents.ts";
import {
  CodexQuestions,
  codexQuestionId,
  codexQuestionReply,
  parseCodexAsyncQuestions,
  parseCodexQuestionReply,
  pendingCodexQuestions,
} from "./codex-questions.ts";

const REF = "codex:01a24609-d974-7923-84f3-0eb3c7e73eeb" as const;
const NOW = Date.parse("2026-12-05T12:20:00Z");

function call(callId: string, args: unknown, at = "2026-12-05T12:13:45.653Z"): string {
  return JSON.stringify({
    timestamp: at,
    type: "response_item",
    payload: { type: "function_call", name: "request_user_input_async", arguments: JSON.stringify(args), call_id: callId },
  });
}

function user(text: string, at = "2026-12-05T12:15:00Z"): string {
  return JSON.stringify({ timestamp: at, type: "response_item", payload: { type: "message", role: "user", content: [{ type: "input_text", text }] } });
}

const ASKED = { questions: [{ title: "出现报错的是哪一端？", options: ["Windows 客户端", "Android 客户端"] }] };

describe("Codex request_user_input_async", () => {
  it("reads the documented shape and the blocking tool's shape", () => {
    expect(parseCodexAsyncQuestions(JSON.stringify(ASKED))).toEqual([
      { title: "出现报错的是哪一端？", card: { question: "出现报错的是哪一端？", options: [{ label: "Windows 客户端" }, { label: "Android 客户端" }] } },
    ]);
    expect(parseCodexAsyncQuestions({ questions: [{ id: "q", header: "范围", question: "改哪些？", options: [{ label: "全部", description: "四端" }] }] })).toEqual([
      { title: "改哪些？", id: "q", card: { question: "改哪些？", header: "范围", options: [{ label: "全部", description: "四端" }] } },
    ]);
    // a free-text question has no options; equal titles are told apart on the card only
    const twice = parseCodexAsyncQuestions({ questions: [{ title: "原因？" }, { title: "原因？", options: [] }] });
    expect(twice?.map((entry) => entry.card.question)).toEqual(["原因？", "原因？ (2)"]);
    expect(twice?.map((entry) => entry.title)).toEqual(["原因？", "原因？"]);
    expect(parseCodexAsyncQuestions({ questions: [{ options: ["a"] }] })).toBeNull();
    expect(parseCodexAsyncQuestions("not json")).toBeNull();
  });

  it("answers in the Codex app's envelope", () => {
    const entries = parseCodexAsyncQuestions(ASKED)!;
    const text = codexQuestionReply("call_edef", entries, { "出现报错的是哪一端？": "Android 客户端" });
    expect(text).toBe(
      "<send_user_message_question_reply>\n" +
        '[{"questionItemId":"[\\"request_user_input_async\\",\\"call_edef\\",0]","question":"出现报错的是哪一端？","answer":"Android 客户端"}]\n' +
        "</send_user_message_question_reply>\n",
    );
    expect(parseCodexQuestionReply(text)).toEqual([{ callId: "call_edef", index: 0, question: "出现报错的是哪一端？", answer: "Android 客户端" }]);
    expect(parseCodexQuestionReply("就选 Android")).toBeNull();
  });

  it("keeps a question open until a reply names it or the person writes something else", () => {
    const asked = [call("call_1", ASKED), call("call_2", { questions: [{ title: "现在发吗？", options: ["发"] }] })];
    expect(pendingCodexQuestions(asked).map((entry) => entry.callId)).toEqual(["call_1", "call_2"]);
    const reply = codexQuestionReply("call_1", parseCodexAsyncQuestions(ASKED)!, { "出现报错的是哪一端？": "Windows 客户端" });
    expect(pendingCodexQuestions([...asked, user(reply)]).map((entry) => entry.callId)).toEqual(["call_2"]);
    // what the CLI injects as `user` is not the person
    expect(pendingCodexQuestions([...asked, user("<environment_context>\n</environment_context>")])).toHaveLength(2);
    expect(pendingCodexQuestions([...asked, user("<!-- nexagent-team: mail -->\n…")])).toHaveLength(2);
    expect(pendingCodexQuestions([...asked, user("松开不发送，填回草稿")])).toEqual([]);
    expect(pendingCodexQuestions([...asked, "{broken", ""])).toHaveLength(2);
  });
});

describe("CodexQuestions cards", () => {
  function setup(lines: string[]) {
    const emitted: DeviceCliMessage[] = [];
    let linked = true;
    const questions = new CodexQuestions({
      emit: (message) => {
        if (!linked) return false;
        emitted.push(message);
        return true;
      },
      linked: () => linked,
      now: () => NOW,
      readTail: async () => lines,
    });
    return { emitted, questions, lines, unlink: () => { linked = false; }, relinkNow: () => { linked = true; questions.relink(); } };
  }
  const requests = (emitted: DeviceCliMessage[]) => emitted.filter((m): m is Extract<DeviceCliMessage, { type: "cli.request" }> => m.type === "cli.request");

  it("raises one question card per unanswered call and answers it with the reply text", async () => {
    const { emitted, questions } = setup([call("call_edef", ASKED)]);
    await questions.check(REF, "rollout.jsonl");
    await questions.check(REF, "rollout.jsonl");
    const [card] = requests(emitted);
    expect(requests(emitted)).toHaveLength(1);
    expect(card).toMatchObject({
      ref: REF,
      id: codexQuestionId(REF, "call_edef"),
      kind: "question",
      tool: "request_user_input_async",
      summary: "出现报错的是哪一端？",
      questions: [{ question: "出现报错的是哪一端？", options: [{ label: "Windows 客户端" }, { label: "Android 客户端" }] }],
    });
    expect(card.id.length).toBeLessThanOrEqual(128);
    expect(() => questions.reply(card.id, "allow", {})).toThrow();
    const reply = questions.reply(card.id, "allow", { "出现报错的是哪一端？": "Android 客户端" });
    expect(reply?.ref).toBe(REF);
    expect(parseCodexQuestionReply(reply!.text)?.[0]?.answer).toBe("Android 客户端");
    // a failed send keeps the card; a delivered one is settled and never raised again
    expect(questions.owns(card.id)).toBe(true);
    expect(questions.hasPendingFor(REF)).toBe(true);
    expect(questions.refOf(card.id)).toBe(REF);
    questions.settle(card.id);
    expect(questions.owns(card.id)).toBe(false);
    expect(questions.hasPendingFor(REF)).toBe(false);
    await questions.check(REF, "rollout.jsonl");
    expect(requests(emitted)).toHaveLength(1);
  });

  it("dismissing sends nothing; an answer in the Codex app or an old question closes or skips the card", async () => {
    const { emitted, questions, lines } = setup([call("call_a", ASKED)]);
    await questions.check(REF, "rollout.jsonl");
    const [card] = requests(emitted);
    expect(questions.reply(card.id, "deny")).toBeNull();
    expect(questions.owns(card.id)).toBe(false);

    lines.splice(0, lines.length, call("call_b", ASKED));
    await questions.check(REF, "rollout.jsonl");
    const second = requests(emitted).at(-1)!;
    lines.push(user(codexQuestionReply("call_b", parseCodexAsyncQuestions(ASKED)!, { "出现报错的是哪一端？": "Windows 客户端" })));
    await questions.check(REF, "rollout.jsonl");
    expect(emitted.at(-1)).toEqual({ type: "cli.request.resolved", id: second.id, by: "terminal" });

    lines.splice(0, lines.length, call("call_old", ASKED, "2026-12-03T12:00:00Z"));
    await questions.check(REF, "rollout.jsonl");
    expect(requests(emitted).map((m) => m.id)).not.toContain(codexQuestionId(REF, "call_old"));
  });

  it("announces open cards again when Core comes back and closes a session's cards when it goes", async () => {
    const { emitted, questions, unlink, relinkNow } = setup([call("call_c", ASKED)]);
    unlink();
    await questions.check(REF, "rollout.jsonl");
    expect(emitted).toHaveLength(0);
    relinkNow();
    expect(requests(emitted)).toHaveLength(1);
    questions.drop(REF);
    expect(emitted.at(-1)).toEqual({ type: "cli.request.resolved", id: codexQuestionId(REF, "call_c"), by: "gone" });
  });
});
