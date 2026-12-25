import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CoreStore } from "../store.ts";
import type { AgentModule } from "../agents.ts";
import type { TaskRuntime } from "../runtime.ts";
import { messageEvent } from "../testing/fake-feishu.ts";
import { FeishuModule } from "./module.ts";
import { feishuTools } from "./tools.ts";
import {
  buildJevGatePayload,
  judgeGroupMessageWithJev,
  chooseGroupInteraction,
  type JevAssessment,
  DEFAULT_JEV_CONFIG,
  evaluateJevScores,
  evaluatePreGate,
  resolveJevConfig,
  type JevJudgeInput,
} from "./jev.ts";
import { FeishuStickerStore } from "./stickers.ts";

const PNG_1X1_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVm0AAAAASUVORK5CYII=";
const social: JevAssessment = {
  named: 0.1, followup: 0.1, banter: 0.85, needsAnswer: 0.03, wantsSilence: 0.01,
  recipient: { value: "group", probability: 0.97 },
  reaction: { value: "none", probability: 0.99 },
};
const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => { for (const fn of cleanups.splice(0).reverse()) await fn(); });
const settle = () => new Promise((resolve) => setTimeout(resolve, 40));

describe("Feishu Jev gate logic", () => {
  it("applies deterministic pre-gate before Jev and evaluates truth-table scores", () => {
    const config = resolveJevConfig(undefined, { aliases: ["Man", "暴躁老哥"] });
    const base = { isSelf: false, isOtherBot: false, mentionedBot: false, mentionedOthers: false, isReplyToBot: false, text: "今天什么情况", hasImage: false, botNames: ["Man", "暴躁老哥"], config };
    expect(evaluatePreGate({ ...base, isSelf: true })).toEqual({ decision: "ignore", reason: "self_message" });
    expect(evaluatePreGate({ ...base, mentionedBot: true })).toEqual({ decision: "allow", reason: "mention" });
    expect(evaluatePreGate({ ...base, mentionedOthers: true })).toEqual({ decision: "ignore", reason: "mention_other" });
    expect(evaluatePreGate({ ...base, mentionedOthers: true, isReplyToBot: true })).toEqual({ decision: "allow", reason: "reply_to_bot" });
    expect(evaluatePreGate({ ...base, text: "暴躁老哥，你怎么看" })).toEqual({ decision: "allow", reason: "name_prefix" });
    expect(evaluatePreGate({ ...base, text: "哈哈哈" })).toEqual({ decision: "ignore", reason: "short_ack" });
    expect(evaluatePreGate({ ...base, text: "嗯", recentAssistant: true })).toEqual({ decision: "jev" });
    expect(evaluatePreGate({ ...base, text: "嗯" })).toEqual({ decision: "ignore", reason: "short_ack" });
    expect(evaluatePreGate({ ...base, text: "", hasImage: true })).toEqual({ decision: "jev" });
    expect(evaluatePreGate(base)).toEqual({ decision: "jev" });

    expect(evaluateJevScores({ named: 0.4, followup: 0.1, banter: 0.2 }, config)).toMatchObject({ allow: true, reason: "named" });
    expect(evaluateJevScores({ named: 0.2, followup: 0.36, banter: 0.2 }, config)).toMatchObject({ allow: true, reason: "followup" });
    expect(evaluateJevScores({ named: 0.1, followup: 0.1, banter: 0.85 }, config)).toMatchObject({ allow: true, reason: "banter" });
    expect(evaluateJevScores({ named: 0.1, followup: 0.1, banter: 0.8 }, config)).toMatchObject({ allow: false, reason: "below_threshold" });
    expect(evaluateJevScores({ named: 0.1, followup: 0.1, banter: 0.99 }, { ...config, banterEnabled: false })).toMatchObject({ allow: false, reason: "below_threshold" });
  });

  it("gives help priority, acknowledges thanks, and leaves other people's exchanges alone", () => {
    const decide = (scores: Partial<JevAssessment>, style = DEFAULT_JEV_CONFIG.interactionStyle) =>
      chooseGroupInteraction({ ...social, ...scores }, { ...DEFAULT_JEV_CONFIG, interactionStyle: style }, false);
    const joke: Partial<JevAssessment> = { sticker: { value: "sticker_1", probability: 0.93 }, reaction: { value: "LAUGH", probability: 0.94 } };
    expect(decide({ ...joke, needsAnswer: 0.95 })).toMatchObject({ action: "text" });
    expect(chooseGroupInteraction({ ...social, wantsSilence: 0.97 }, DEFAULT_JEV_CONFIG, true)).toMatchObject({ action: "silence", reason: "no_reply_requested" });
    expect(decide(joke)).toMatchObject({ action: "sticker", stickerId: "sticker_1" });
    expect(decide(joke, "quiet")).toMatchObject({ action: "silence" });
    expect(decide({ followup: 0.98, reaction: { value: "HEART", probability: 0.97 } })).toMatchObject({ action: "react", emoji: "HEART" });
    expect(decide({ ...joke, needsAnswer: 0.92, recipient: { value: "others", probability: 0.98 } })).toMatchObject({ action: "silence", reason: "other_participants" });
    expect(decide({ reaction: { value: "THUMBSUP", probability: 0.76 } }, "lively")).toMatchObject({ action: "react" });
    expect(decide({ banter: 0.2, reaction: { value: "THUMBSUP", probability: 0.76 } })).toMatchObject({ action: "silence" });
  });

  it("lets the assistant join a joke with a line of its own from the group's threshold on, and not below it", () => {
    const config = { ...DEFAULT_JEV_CONFIG, banterThreshold: 0.6 };
    const decide = (scores: Partial<JevAssessment>, changes: Partial<typeof config> = {}, explicit = false) =>
      chooseGroupInteraction({ ...social, ...scores }, { ...config, ...changes }, explicit);
    const banter = { action: "text", reason: "banter" };
    expect(decide({ banter: 0.6 })).toEqual(banter);
    expect(decide({ banter: 0.59 })).toMatchObject({ action: "silence", reason: "below_threshold" });
    // The assistant may still choose the laugh or a sticker itself; an unclear audience does not forbid a joke.
    expect(decide({ banter: 0.7, reaction: { value: "LAUGH", probability: 0.95 } })).toEqual(banter);
    expect(decide({ banter: 0.7, recipient: { value: "unclear", probability: 0.9 } })).toEqual(banter);
    expect(decide({ banter: 0.7, needsAnswer: 0.5 })).toEqual(banter);
    expect(decide({ banter: 0.7, sticker: { value: "sticker_1", probability: 0.93 } })).toMatchObject({ action: "sticker" });
    // Other people's exchanges, a request for silence and the owner's settings come first.
    expect(decide({ banter: 0.99, recipient: { value: "others", probability: 0.9 } })).toMatchObject({ action: "silence" });
    expect(decide({ banter: 0.99, wantsSilence: 0.95 })).toMatchObject({ action: "silence" });
    expect(decide({ banter: 0.99 }, { banterEnabled: false })).toMatchObject({ action: "silence" });
    expect(decide({ banter: 0.99 }, { interactionStyle: "quiet" })).toMatchObject({ action: "silence" });
    expect(decide({ banter: 0.99 }, {}, true)).toMatchObject({ action: "text", reason: "direct_address" });
  });

  it("sends one typed image decision through the common service and validates all choices", async () => {
    vi.stubEnv("TYPESAFE_API_KEY", "feishu-only");
    vi.stubEnv("TYPESAFE_JEV_PROXY", "");
    vi.stubEnv("NEX_TRANSLATION_JEV_PROXY", "");
    const fetch = vi.fn<typeof globalThis.fetch>();
    vi.stubGlobal("fetch", fetch);
    cleanups.push(async () => { vi.unstubAllGlobals(); vi.unstubAllEnvs(); });
    const input: JevJudgeInput = {
      groupName: "fixture", assistantName: "agent", aliases: [], recentMessages: [],
      currentMessage: { sender: "sender", text: "[图片]", mentions: [], is_reply_to_assistant: false, has_image: true },
      image: { bytes: Buffer.from(PNG_1X1_B64, "base64"), mime: "image/png" },
      stickers: [{ id: "s1", name: "hi", tags: [], usage: "greeting" }], config: DEFAULT_JEV_CONFIG,
    };
    const no = { type: "noul", noul: 0.1 };
    const answers = {
      named: no, followup: no, banter: no, needsAnswer: no, wantsSilence: no,
      recipient: { type: "choice", choice: "group", probabilities: { assistant: 0, group: 1, others: 0, unclear: 0 } },
      reaction: { type: "choice", choice: "none", probabilities: { HEART: 0, THUMBSUP: 0, LAUGH: 0, none: 1 } },
      sticker: { type: "choice", choice: "s1", probabilities: { s1: 1, none: 0 } },
    };
    const store = {} as CoreStore;
    fetch.mockResolvedValueOnce(Response.json({ answers }));
    expect(await judgeGroupMessageWithJev(store, input)).toMatchObject({ sticker: { value: "s1", probability: 1 } });
    const init = fetch.mock.calls[0]![1]!;
    expect(new Headers(init.headers).get("TypeSafe-Danger-Zone-Images")).toBe("true");
    expect(JSON.parse(String(init.body))).toMatchObject({ model: "jev-1.14.0", assets: { current_image: { format: "png" } },
      questions: { named: { type: "noul" }, sticker: { criteria: { s1: { name: "hi" } } } } });
    fetch.mockResolvedValueOnce(Response.json({ answers: { ...answers, sticker: { ...answers.sticker, choice: "other" } } }));
    await expect(judgeGroupMessageWithJev(store, input)).rejects.toThrow("malformed");
  });

  it("packs raw PNG/JPEG base64 images into TypeSafe top-level assets map", () => {
    const built = buildJevGatePayload({
      groupName: "吹水群",
      assistantName: "Man",
      aliases: ["暴躁老哥"],
      recentMessages: [],
      currentMessage: { sender: "胡久升", text: "[图片]", mentions: [], is_reply_to_assistant: false, has_image: true },
      image: { bytes: Buffer.from(PNG_1X1_B64, "base64"), mime: "image/png" },
      config: DEFAULT_JEV_CONFIG,
    });
    expect(built.hasImageAsset).toBe(true);
    expect(built.body.assets?.current_image).toMatchObject({ type: "image", format: "png", data_base64: PNG_1X1_B64 });
    expect(built.body.state.current_message).toMatchObject({ image: "current_image" });
  });
});

describe("Global Feishu sticker store", () => {
  it("stores, deduplicates, scores matches, and caches per-app resource keys", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "feishu-stickers-"));
    const store = new CoreStore(dir, randomBytes(32), "synthetic");
    cleanups.push(async () => { store.close(); rmSync(dir, { recursive: true, force: true }); });
    const module = new FeishuModule(store, () => {}, {} as AgentModule, { taskRoot: (id: string) => id } as TaskRuntime, { registerApp: async () => { throw new Error("unused"); } });
    cleanups.push(async () => { await module.close(); });
    const stickers = new FeishuStickerStore(store);

    const first = stickers.create({ name: "小土豆叹气", tags: ["叹气", "无语", "摆烂"], usageHint: "无语、累了", dataBase64: `data:image/png;base64,${PNG_1X1_B64}` });
    expect(first.created).toBe(true);
    const dup = stickers.create({ name: "重复图", tags: ["重复"], dataBase64: PNG_1X1_B64, appId: "cli_a", imageKey: "img_a" });
    expect(dup.created).toBe(false);
    expect(dup.sticker.id).toBe(first.sticker.id);
    expect(stickers.getKeys(first.sticker.id, "cli_a")).toEqual({ imageKey: "img_a" });

    const second = stickers.create({ name: "张维为一手好牌", tags: ["稳了", "有底气"], usageHint: "稳了、优势", stickerFileKey: "file_zww", appId: "cli_a" });
    expect(stickers.match("张维为一手好牌")?.id).toBe(second.sticker.id);
    expect(stickers.match("摆烂")?.id).toBe(first.sticker.id);
    expect(stickers.match("完全不存在的词")).toBeUndefined();

    const updated = stickers.update(first.sticker.id, { tags: ["叹气", "累麻了"] });
    expect(updated.tags).toEqual(["叹气", "累麻了"]);
    stickers.remove(second.sticker.id);
    expect(stickers.list()).toHaveLength(1);
  });
});

describe("FeishuModule Jev mode & atomic tools", () => {
  it("feeds the last 5 group messages to Jev, supports dynamic config tuning, and suppresses fallback after atomic actions", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "feishu-jev-"));
    const store = new CoreStore(dir, randomBytes(32), "synthetic");
    const botId = store.createBot("Man", "暴躁老哥");
    let seq = 0;
    const sent: Array<{ method: string; path: string; body: Record<string, unknown> }> = [];
    const jevCalls: JevJudgeInput[] = [];
    let nextScores: JevAssessment = { ...social, needsAnswer: 0.95 };
    const send = vi.fn((_bot: string, _text: string, _client: string, _session: string, options: { conversationId?: string }) => ({
      taskId: `task-${++seq}`,
      conversationId: options.conversationId ?? `conv-${seq}`,
      messageId: `in-${seq}`,
    }));
    const agents = { send, createTopic: vi.fn(), publish: vi.fn() } as unknown as AgentModule;
    const runtime = { taskRoot: (id: string) => id } as unknown as TaskRuntime;
    const channel = new FeishuModule(store, () => {}, agents, runtime, {
      registerApp: async () => { throw new Error("unused"); },
      uploadImage: async (_appId, bytes) => {
        expect(Buffer.from(bytes).toString("base64")).toBe(PNG_1X1_B64);
        return "img_uploaded_1";
      },
      sendRequest: async (_appId, method, endpoint, body) => {
        if (method === "GET" && endpoint.includes("/members")) {
          return { data: { items: [{ member_id: "ou_hu", name: "胡久升" }, { member_id: "ou_zhang", name: "张佳预" }] } };
        }
        sent.push({ method, path: endpoint, body: (body ?? {}) as Record<string, unknown> });
        if (endpoint.endsWith("/reactions")) return { data: { reaction_id: "test_reaction" } };
        return { data: { message_id: `out-${sent.length}` } };
      },
      jevDecider: async (input) => {
        jevCalls.push(input);
        return nextScores;
      },
    });
    cleanups.push(async () => { await channel.close(); store.close(); rmSync(dir, { recursive: true, force: true }); });

    const connectorId = "conn-jev";
    store.insert("personal_connectors", { id: connectorId, kind: "feishu", ...store.scope(), name: "飞书", url: "https://open.feishu.cn", transport: "http", enabled: 1, version: 1, credential: null, tools_json: JSON.stringify(feishuTools), created_at: Date.now() });
    store.insert("personal_feishu_apps", { connector_id: connectorId, app_id: "cli_jev", brand: "feishu", app_secret: "", owner_open_id: "ou_owner", bot_id: botId, bot_open_id: "ou_bot", connection: "connected", created_at: Date.now() });
    store.run("INSERT INTO feishu_group_settings(app_id,chat_id,name,kind,trigger,reply_in_thread,context,in_group,version,refreshed_at,updated_at) VALUES('cli_jev','oc_only','OnlyMans','group','jev',0,'',1,1,?,?)", Date.now(), Date.now());
    channel.claimGroup({ appId: "cli_jev", chatId: "oc_only", actorOpenId: "ou_owner" });
    channel.saveGroup({ id: connectorId, chatId: "oc_only", trigger: "jev", replyInThread: false, context: "", version: 1, jevConfig: { aliases: ["暴躁老哥"], jevContextCount: 5, botContextCount: 8 } });

    // Seed 6 prior short/ignored messages; Jev must only receive the latest 5.
    for (let i = 1; i <= 6; i++) {
      channel.receiveMessage("cli_jev", messageEvent({ appId: "cli_jev", messageId: `om_pre_${i}`, chatId: "oc_only", chatType: "group", senderOpenId: "ou_hu", content: JSON.stringify({ text: `嗯` }) }));
      await settle();
    }
    expect(send).not.toHaveBeenCalled();

    // Message 7 triggers Jev with 5 recent context messages and real member names.
    channel.receiveMessage("cli_jev", messageEvent({ appId: "cli_jev", messageId: "om_joke", chatId: "oc_only", chatType: "group", senderOpenId: "ou_zhang", content: JSON.stringify({ text: "哈哈额度又掉了，大家帮我看看日志怎么回事" }) }));
    await settle();
    expect(jevCalls).toHaveLength(1);
    expect(jevCalls[0].recentMessages).toHaveLength(5);
    expect(jevCalls[0].currentMessage.sender).toBe("张佳预");
    expect(send).toHaveBeenCalledTimes(1);
    expect(store.get("SELECT trigger_reason FROM personal_feishu_messages WHERE message_id='om_joke'")?.trigger_reason).toBe("jev_text");

    // Atomic tools: send standalone text with @mention, add reaction, and send sticker.
    const { sticker } = channel.stickers.create({ name: "张维为一手好牌", tags: ["稳了"], usageHint: "稳了", dataBase64: PNG_1X1_B64 });
    const exec = (tool: string, parameters: Record<string, unknown>) =>
      channel.execute({ id: `call-${tool}`, task_id: "task-1" }, { action: "connector.call", connectorId, connectorVersion: 1, tool, parameters }, async () => {});
    await exec("feishu_send", { content: "稳了兄弟", format: "text", mentions: ["张佳预"] });
    await exec("feishu_react", { emoji_type: "THUMBSUP" });
    await exec("feishu_sticker", { query: "稳了", reply_to: "om_joke" });
    expect(sent[0]).toMatchObject({ path: "/open-apis/im/v1/messages?receive_id_type=chat_id", body: { msg_type: "text", content: JSON.stringify({ text: '<at user_id="ou_zhang">张佳预</at> 稳了兄弟' }) } });
    expect(sent[1]).toMatchObject({ path: "/open-apis/im/v1/messages/om_joke/reactions", body: { reaction_type: { emoji_type: "THUMBSUP" } } });
    expect(sent[2]).toMatchObject({ path: "/open-apis/im/v1/messages/om_joke/reply", body: { msg_type: "image", content: JSON.stringify({ image_key: "img_uploaded_1" }) } });
    expect(channel.stickers.get(sticker.id)?.useCount).toBe(1);

    await exec("feishu_send", { content: "@ou_demo **看这里**", mentions: ["ou_demo"], reply_to: "om_joke", reply_in_thread: true });
    expect(sent[3]).toMatchObject({ path: "/open-apis/im/v1/messages/om_joke/reply", body: { msg_type: "post", reply_in_thread: true } });
    expect(JSON.parse(String(sent[3].body.content))).toEqual({
      zh_cn: { content: [[{ tag: "md", text: '<at user_id="ou_demo">ou_demo</at> **看这里**' }]] },
    });
    await exec("feishu_send", { content: "- 甲\n- 乙", format: "post", mentions: ["ou_demo"] });
    expect(JSON.parse(String(sent[4].body.content))).toEqual({
      zh_cn: { content: [[{ tag: "md", text: '<at user_id="ou_demo">ou_demo</at>\n- 甲\n- 乙' }]] },
    });
    await exec("feishu_send", { content: "**汇报**", format: "card" });
    expect(sent[5].body.msg_type).toBe("interactive");
    const oversize = await exec("feishu_send", { content: "**汇报**\n" + "字".repeat(11_000) });
    expect(oversize).toMatchObject({ isError: true });
    expect(sent).toHaveLength(6);

    // Fallback reply on onPublished must be suppressed because task-1 already took atomic Feishu actions.
    const beforeCount = sent.length;
    // agent_messages.task_id references tasks(id): create the routing task row first
    const taskSession = store.get("SELECT id FROM user_sessions LIMIT 1")!;
    const taskConversation = store.createConversation(botId, "jev-task");
    store.run("INSERT INTO tasks(id,workspace_id,owner_user_id,conversation_id,bot_id,initiated_by_session_id,authorized_session_id,objective,status,legacy_max_model_calls,legacy_max_tool_calls,legacy_token_budget,legacy_deadline_at,created_at) VALUES('task-1',?,?,?,?,?,?,?,?,?,?,?,?,?)",
      store.workspace, store.owner, taskConversation, botId, taskSession.id, taskSession.id, "fixture", "queued", 1, 1, 1, Date.now() + 1, Date.now());
    store.run("INSERT INTO agent_messages(id,bot_id,workspace_id,owner_user_id,seq,role,kind,content,task_id,source_key,created_at) VALUES('pub-1',?,?,?,1,'assistant','message','内部收尾总结','task-1','answer:1',?)", botId, store.workspace, store.owner, Date.now());
    channel.onPublished(botId, { messageId: "pub-1" });
    await settle();
    expect(sent).toHaveLength(beforeCount);

    // Dynamically raise banterThreshold to 0.95 via saveGroup and verify the same 0.85 score is now ignored.
    nextScores = social;
    channel.saveGroup({ id: connectorId, chatId: "oc_only", trigger: "jev", replyInThread: false, context: "", version: 2, jevConfig: { banterThreshold: 0.95 } });
    channel.receiveMessage("cli_jev", messageEvent({ appId: "cli_jev", messageId: "om_joke_2", chatId: "oc_only", chatType: "group", senderOpenId: "ou_zhang", content: JSON.stringify({ text: "又开始吹牛了大家快看" }) }));
    await settle();
    expect(send).toHaveBeenCalledTimes(1);
    const decisions = channel.jevDecisions({ id: connectorId, chatId: "oc_only", limit: 10 });
    expect(decisions[0]).toMatchObject({ messageId: "om_joke_2", outcome: "ignored", reason: "below_threshold", banter: 0.85 });

    const receive = (messageId: string, text: string, parentId?: string) =>
      channel.receiveMessage("cli_jev", messageEvent({ appId: "cli_jev", messageId, chatId: "oc_only", chatType: "group", senderOpenId: "ou_zhang", parentId, content: JSON.stringify({ text }) }));
    const latest = () => channel.jevDecisions({ id: connectorId, chatId: "oc_only", limit: 1 })[0];
    nextScores = { ...social, followup: 0.96, reaction: { value: "HEART", probability: 0.98 } };
    receive("om_thanks", "谢谢");
    await settle();
    receive("om_thanks", "谢谢");
    await settle();
    expect(sent.filter(x => x.path.endsWith("/om_thanks/reactions"))).toHaveLength(1);
    expect(latest()).toMatchObject({ outcome: "sent", interaction: { decision: { action: "react", emoji: "HEART" } } });

    channel.saveGroup({ id: connectorId, chatId: "oc_only", version: 3, trigger: "jev", replyInThread: false, context: "", jevConfig: { observeSocial: true } });
    receive("om_shadow", "Man，谢谢啦");
    await settle();
    expect(latest()).toMatchObject({ messageId: "om_shadow", outcome: "observed" });
    expect(sent.some(x => x.path.includes("om_shadow"))).toBe(false);
    expect(send).toHaveBeenCalledTimes(1);

    channel.saveGroup({ id: connectorId, chatId: "oc_only", version: 4, trigger: "jev", replyInThread: false, context: "", jevConfig: { observeSocial: false } });
    // Move the earlier manual send outside the group cooldown, keeping it within the repetition window.
    store.run("UPDATE feishu_task_actions SET created_at=? WHERE action='sticker'", Date.now() - 600_000);
    const fresh = channel.stickers.create({ name: "笑出声", tags: ["太好笑了"], stickerFileKey: "file_laugh", appId: "cli_jev" }).sticker;
    nextScores = { ...social, banter: 0.99, sticker: { value: fresh.id, probability: 0.97 } };
    receive("om_new_joke", "给大家看个笑话，太好笑了");
    await settle();
    expect(jevCalls.at(-1)?.stickers?.map(s => s.id)).toEqual([fresh.id]);
    expect(sent.filter(x => x.path.includes("om_new_joke"))).toEqual([expect.objectContaining({ body: expect.objectContaining({ msg_type: "sticker" }) })]);
    expect(latest()).toMatchObject({ outcome: "sent", interaction: { decision: { action: "sticker", stickerId: fresh.id } } });
    receive("om_more", "这梗还可以再来一遍");
    await settle();
    expect(jevCalls.at(-1)?.stickers).toEqual([]);
    // No sticker is left, so the assistant is asked for a line; the next jokes right after it are not held back.
    expect(latest()).toMatchObject({ outcome: "allowed", reason: "banter", interaction: { decision: { action: "text" } } });
    expect(send).toHaveBeenCalledTimes(2);
    expect(store.get("SELECT trigger_reason FROM personal_feishu_messages WHERE message_id='om_more'")?.trigger_reason).toBe("banter");
    for (const messageId of ["om_again_1", "om_again_2", "om_again_3"]) { receive(messageId, "这个笑话我还能讲一天"); await settle(); }
    expect(send).toHaveBeenCalledTimes(5);

    channel.saveGroup({ id: connectorId, chatId: "oc_only", version: 5, trigger: "jev", replyInThread: false, context: "", jevConfig: { observeSocial: true } });
    receive("om_watched", "再来一个冷笑话");
    await settle();
    expect(latest()).toMatchObject({ messageId: "om_watched", outcome: "observed", reason: "banter" });
    expect(send).toHaveBeenCalledTimes(5);
  });
});
