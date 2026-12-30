import { appendFile, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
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

  it.each(["turn_aborted", "thread_rolled_back", "task_started", "turn_started"])("retires only earlier calls on %s", type => {
    const event = JSON.stringify({ type: "event_msg", payload: { type } });
    expect(pendingCodexQuestions([call("old", ASKED), event, call("new", ASKED)]).map(q => q.callId)).toEqual(["new"]);
  });

  it("does not confuse matching labels, malformed replies or long call IDs", () => {
    const a = "call_" + "x".repeat(128), b = a + "b";
    expect(codexQuestionId(REF, a)).not.toBe(codexQuestionId(REF, b));
    const asked = [call(a, ASKED), call(b, ASKED)];
    const reply = codexQuestionReply(a, parseCodexAsyncQuestions(ASKED)!, { "出现报错的是哪一端？": "Windows 客户端" });
    const event = (message: string) => JSON.stringify({ type: "event_msg", payload: { type: "user_message", message } });
    expect(pendingCodexQuestions([...asked, event(reply.replace("request_user_input_async", "wrong"))])).toHaveLength(2);
    expect(pendingCodexQuestions([...asked, event(reply)]).map(q => q.callId)).toEqual([b]);
  });

  it("keeps a question open until a reply names it or the person writes something else", () => {
    const asked = [call("call_1", ASKED), call("call_2", { questions: [{ title: "现在发吗？", options: ["发"] }] })];
    expect(pendingCodexQuestions(asked).map((entry) => entry.callId)).toEqual(["call_1", "call_2"]);
    const reply = codexQuestionReply("call_1", parseCodexAsyncQuestions(ASKED)!, { "出现报错的是哪一端？": "Windows 客户端" });
    expect(pendingCodexQuestions([...asked, user(reply)]).map((entry) => entry.callId)).toEqual(["call_2"]);
    expect(pendingCodexQuestions([...asked, user(reply), call("call_1", ASKED)]).map(q => q.callId)).toEqual(["call_2"]);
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

  it("keeps outstanding calls across long tool output, restart, split UTF-8 lines and a rewritten rollout", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-questions-"));
    const file = path.join(root, "rollout.jsonl");
    const messages: DeviceCliMessage[] = [];
    const open = () => new CodexQuestions({ now: () => NOW, linked: () => true, emit: message => { messages.push(message); return true; } });
    const a = codexQuestionId(REF, "call_a"), b = codexQuestionId(REF, "call_b");
    const output = JSON.stringify({ type: "response_item", payload: { type: "function_call_output", output: "中".repeat(230_000) } }) + "\n";
    try {
      const live = open();
      await writeFile(file, user("start") + "\n" + call("call_a", ASKED) + "\n");
      await live.check(REF, file);
      await appendFile(file, output + call("call_b", ASKED) + "\n" + output);
      await live.check(REF, file);
      expect(requests(messages).map(r => r.id)).toEqual([a, b]);
      expect(live.owns(a)).toBe(true);
      const restarted = open();
      await restarted.check(REF, file);
      expect(restarted.owns(a) && restarted.owns(b)).toBe(true);
      const reply = Buffer.from(user(codexQuestionReply("call_a", parseCodexAsyncQuestions(ASKED)!, { "出现报错的是哪一端？": "电脑" })) + "\n");
      const split = reply.indexOf("电脑") + 1;
      await appendFile(file, reply.subarray(0, split));
      expect(await restarted.check(REF, file)).toBe(false);
      expect(restarted.owns(a)).toBe(true);
      await appendFile(file, Buffer.concat([reply.subarray(split), Buffer.from(output)]));
      await restarted.check(REF, file);
      expect(restarted.owns(a)).toBe(false);
      expect(restarted.owns(b)).toBe(true);
      await writeFile(file, call("call_replaced", ASKED) + "\n");
      await restarted.check(REF, file);
      expect(restarted.owns(b)).toBe(false);
      expect(restarted.owns(codexQuestionId(REF, "call_replaced"))).toBe(true);
      await appendFile(file, user("ordinary user message") + "\n" + output);
      await restarted.check(REF, file);
      expect(restarted.openCount).toBe(0);
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  it("replays only proven closures on cold start, including across a turn boundary", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-question-recovery-"));
    const file = path.join(root, "rollout.jsonl");
    const messages: DeviceCliMessage[] = [];
    let linked = false;
    const cards = new CodexQuestions({ now: () => NOW, linked: () => linked,
      emit: message => { messages.push(message); return true; } });
    const event = (type: string) => JSON.stringify({ type: "event_msg", payload: { type } });
    const answer = codexQuestionReply("a", parseCodexAsyncQuestions(ASKED)!, { "出现报错的是哪一端？": "手机" });
    try {
      await writeFile(file, [call("old", ASKED), event("task_started"), call("a", ASKED),
        call("live", ASKED), event("task_complete"), user(answer)].join("\n") + "\n");
      expect(await cards.check(REF, file)).toBe(true);
      expect(messages).toHaveLength(0);
      linked = true;
      cards.relink();
      const expected = ["old", "a"].map(id => ({ type: "cli.request.resolved", id: codexQuestionId(REF, id), by: "terminal" }));
      expect(messages.slice(0, 2)).toEqual(expected);
      expect(requests(messages).map(row => row.id)).toEqual([codexQuestionId(REF, "live")]);
      messages.length = 0;
      cards.relink(); // previous socket accepted the write but Core may not have committed
      expect(messages.slice(0, 2)).toEqual(expected);
      await writeFile(file, call("old", ASKED) + "\n");
      await cards.check(REF, file);
      expect(cards.owns(codexQuestionId(REF, "old"))).toBe(false);
      cards.clear();
      messages.length = 0;
      cards.relink();
      expect(messages).toEqual([]);
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  it("checks again before relinking an unchanged session and never reannounces a retired call", async () => {
    const { questions, lines, emitted } = setup([call("q", ASKED)]);
    await questions.check(REF, "rollout");
    lines.push(user("already handled"));
    const check = questions.check(REF, "rollout");
    questions.relink(() => check);
    await check;
    expect(requests(emitted)).toHaveLength(1);
    expect(emitted.at(-1)).toEqual({ type: "cli.request.resolved", id: codexQuestionId(REF, "q"), by: "terminal" });
    lines.splice(0, lines.length, call("q", ASKED));
    await questions.check(REF, "rollout");
    expect(requests(emitted)).toHaveLength(1);
  });

  it("expires an open card before retry or relink even if no rollout record arrives", async () => {
    let now = NOW;
    const emitted: DeviceCliMessage[] = [];
    const cards = new CodexQuestions({ now: () => now, linked: () => true, readTail: async () => [call("q", ASKED)],
      emit: message => { emitted.push(message); return true; } });
    await cards.check(REF, "fixture");
    const [card] = requests(emitted);
    now = card.expiresAt;
    expect(() => cards.reply(card.id, "allow", { "出现报错的是哪一端？": "Windows 客户端" })).toThrow("request is closed");
    expect(emitted.at(-1)).toEqual({ type: "cli.request.resolved", id: card.id, by: "timeout" });
    cards.relink();
    await cards.check(REF, "fixture");
    expect(requests(emitted)).toHaveLength(1);
    expect(cards.hasPendingFor(REF)).toBe(false);
  });

  it("does not resurrect a session dropped during an in-flight read", async () => {
    const questions = new CodexQuestions({ linked: () => true, emit: () => true, now: () => NOW, readTail: async () => [call("q", ASKED)] });
    const reading = questions.check(REF, "old");
    questions.drop(REF);
    await reading;
    expect(questions.openCount).toBe(0);
  });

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
