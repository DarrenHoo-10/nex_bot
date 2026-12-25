import { randomBytes } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CoreStore } from "../store.ts";
import type { AgentModule } from "../agents.ts";
import { TaskRuntime } from "../runtime.ts";
import { messageEvent } from "../testing/fake-feishu.ts";
import { FeishuModule } from "./module.ts";
import { feishuTools } from "./tools.ts";
import {
  buildJevGatePayload,
  decideGroupWake,
  judgeGroupMessageWithJev,
  type JevAssessment,
  DEFAULT_JEV_CONFIG,
  evaluatePreGate,
  resolveJevConfig,
  sanitizeJevPatch,
  type JevJudgeInput,
} from "./jev.ts";
import { FeishuStickerStore } from "./stickers.ts";

const PNG_1X1_B64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aVm0AAAAASUVORK5CYII=";
const quietAssessment: JevAssessment = {
  named: 0.1,
  followup: 0.1,
  banter: 0.1,
  needsAnswer: 0.03,
  wantsSilence: 0.01,
  recipient: { value: "group", probability: 0.95 },
};
const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => { for (const fn of cleanups.splice(0).reverse()) await fn(); });
const settle = () => new Promise((resolve) => setTimeout(resolve, 40));

describe("Feishu Jev gate logic", () => {
  it("applies deterministic pre-gate before Jev", () => {
    const config = resolveJevConfig(undefined, { aliases: ["助手甲", "阿甲"] });
    const base = {
      isSelf: false,
      isOtherBot: false,
      mentionedBot: false,
      mentionedOthers: false,
      isReplyToBot: false,
      text: "今天有什么安排",
      hasImage: false,
      botNames: ["助手甲", "阿甲"],
      config,
    };
    expect(evaluatePreGate({ ...base, isSelf: true })).toEqual({ decision: "ignore", reason: "self_message" });
    expect(evaluatePreGate({ ...base, mentionedBot: true })).toEqual({ decision: "allow", reason: "mention" });
    expect(evaluatePreGate({ ...base, mentionedOthers: true })).toEqual({ decision: "ignore", reason: "mention_other" });
    expect(evaluatePreGate({ ...base, mentionedOthers: true, isReplyToBot: true })).toEqual({ decision: "allow", reason: "reply_to_bot" });
    expect(evaluatePreGate({ ...base, text: "阿甲，你怎么看" })).toEqual({ decision: "allow", reason: "name_prefix" });
    expect(evaluatePreGate({ ...base, text: "哈哈哈" })).toEqual({ decision: "ignore", reason: "short_ack" });
    expect(evaluatePreGate({ ...base, text: "嗯", recentAssistant: true })).toEqual({ decision: "jev" });
    expect(evaluatePreGate({ ...base, text: "嗯" })).toEqual({ decision: "ignore", reason: "short_ack" });
    expect(evaluatePreGate({ ...base, text: "", hasImage: true })).toEqual({ decision: "jev" });
    expect(evaluatePreGate(base)).toEqual({ decision: "jev" });
  });

  it("makes pure wake-only decisions with typed reasons for every branch", () => {
    const decide = (scores: Partial<JevAssessment>, config = DEFAULT_JEV_CONFIG, explicit?: "mention" | "reply_to_bot" | "name_prefix") =>
      decideGroupWake({ ...quietAssessment, ...scores }, config, explicit);

    // Banter at threshold wakes, below threshold ignores, banterEnabled=false ignores.
    expect(decide({ banter: DEFAULT_JEV_CONFIG.banterThreshold })).toEqual({ wake: true, reason: "banter" });
    expect(decide({ banter: 0.8 })).toEqual({ wake: false, reason: "below_threshold" });
    expect(decide({ banter: 0.99 }, { ...DEFAULT_JEV_CONFIG, banterEnabled: false })).toEqual({ wake: false, reason: "below_threshold" });

    // Thanks, naming, follow-up, addressed, explicit mention/reply/prefix, and open group help all wake.
    expect(decide({ followup: 0.96, needsAnswer: 0.03, recipient: { value: "assistant", probability: 0.95 } }))
      .toEqual({ wake: true, reason: "followup" });
    expect(decide({ recipient: { value: "assistant", probability: 0.85 } }))
      .toEqual({ wake: true, reason: "addressed" });
    expect(decide({ recipient: { value: "assistant", probability: 0.69 } }))
      .toEqual({ wake: false, reason: "below_threshold" });
    expect(decide({ named: 0.4, followup: 0.1 })).toEqual({ wake: true, reason: "named" });
    expect(decide({ named: 0.2, followup: 0.36 })).toEqual({ wake: true, reason: "followup" });
    expect(decide({ needsAnswer: 0.8, recipient: { value: "group", probability: 0.65 } }))
      .toEqual({ wake: true, reason: "group_help" });
    expect(decide({ needsAnswer: 0.79, recipient: { value: "group", probability: 0.95 } }))
      .toEqual({ wake: false, reason: "below_threshold" });
    expect(decide({ needsAnswer: 0.95, recipient: { value: "unclear", probability: 0.9 } }))
      .toEqual({ wake: false, reason: "below_threshold" });
    expect(decide({ recipient: { value: "others", probability: 0.98 } }, DEFAULT_JEV_CONFIG, "mention"))
      .toEqual({ wake: true, reason: "mention" });
    expect(decide({}, DEFAULT_JEV_CONFIG, "reply_to_bot")).toEqual({ wake: true, reason: "reply_to_bot" });
    expect(decide({}, DEFAULT_JEV_CONFIG, "name_prefix")).toEqual({ wake: true, reason: "name_prefix" });

    // Exchanges between others and explicit silence requests do not wake.
    expect(decide({ named: 0.9, followup: 0.9, banter: 0.99, needsAnswer: 0.95, recipient: { value: "others", probability: 0.65 } }))
      .toEqual({ wake: false, reason: "other_participants" });
    expect(decide({ wantsSilence: 0.85, needsAnswer: 0.34 }))
      .toEqual({ wake: false, reason: "no_reply_requested" });
    expect(decide({ wantsSilence: 0.97, needsAnswer: 0.02 }, DEFAULT_JEV_CONFIG, "mention"))
      .toEqual({ wake: false, reason: "no_reply_requested" });
    expect(decide({ wantsSilence: 0.97, needsAnswer: 0.35 }, DEFAULT_JEV_CONFIG, "mention"))
      .toEqual({ wake: true, reason: "mention" });
  });

  it("sends one typed image decision without reaction or sticker questions and validates choices", async () => {
    vi.stubEnv("TYPESAFE_API_KEY", "feishu-only");
    vi.stubEnv("TYPESAFE_JEV_PROXY", "");
    vi.stubEnv("NEX_TRANSLATION_JEV_PROXY", "");
    const fetch = vi.fn<typeof globalThis.fetch>();
    vi.stubGlobal("fetch", fetch);
    cleanups.push(async () => { vi.unstubAllGlobals(); vi.unstubAllEnvs(); });
    const input: JevJudgeInput = {
      groupName: "测试讨论群",
      assistantName: "助手甲",
      aliases: [],
      recentMessages: [],
      currentMessage: { sender: "成员甲", text: "[图片]", mentions: [], is_reply_to_assistant: false, has_image: true },
      image: { bytes: Buffer.from(PNG_1X1_B64, "base64"), mime: "image/png" },
      config: DEFAULT_JEV_CONFIG,
    };
    const no = { type: "noul", noul: 0.1 };
    const answers = {
      named: no,
      followup: no,
      banter: { type: "noul", noul: 0.88 },
      needsAnswer: no,
      wantsSilence: no,
      recipient: { type: "choice", choice: "group", probabilities: { assistant: 0, group: 1, others: 0, unclear: 0 } },
    };
    const store = {} as CoreStore;
    fetch.mockResolvedValueOnce(Response.json({ answers }));
    expect(await judgeGroupMessageWithJev(store, input)).toEqual({
      named: 0.1,
      followup: 0.1,
      banter: 0.88,
      needsAnswer: 0.1,
      wantsSilence: 0.1,
      recipient: { value: "group", probability: 1 },
    });
    const init = fetch.mock.calls[0]![1]!;
    expect(new Headers(init.headers).get("TypeSafe-Danger-Zone-Images")).toBe("true");
    const sentPayload = JSON.parse(String(init.body)) as {
      model: string;
      assets: { current_image: { format: string } };
      questions: Record<string, unknown>;
    };
    expect(sentPayload).toMatchObject({
      model: "jev-1.14.0",
      assets: { current_image: { format: "png" } },
      questions: { named: { type: "noul" } },
    });
    expect(Object.keys(sentPayload.questions).sort()).toEqual([
      "banter",
      "followup",
      "named",
      "needsAnswer",
      "recipient",
      "wantsSilence",
    ]);
    fetch.mockResolvedValueOnce(Response.json({ answers: { ...answers, recipient: { ...answers.recipient, choice: "other" } } }));
    await expect(judgeGroupMessageWithJev(store, input)).rejects.toThrow("malformed");
  });

  it("packs raw PNG/JPEG base64 images into TypeSafe top-level assets map", () => {
    const built = buildJevGatePayload({
      groupName: "测试讨论群",
      assistantName: "助手甲",
      aliases: ["阿甲"],
      recentMessages: [],
      currentMessage: { sender: "成员甲", text: "[图片]", mentions: [], is_reply_to_assistant: false, has_image: true },
      image: { bytes: Buffer.from(PNG_1X1_B64, "base64"), mime: "image/png" },
      config: DEFAULT_JEV_CONFIG,
    });
    expect(built.hasImageAsset).toBe(true);
    expect(built.body.assets?.current_image).toMatchObject({ type: "image", format: "png", data_base64: PNG_1X1_B64 });
    expect(built.body.state.current_message).toMatchObject({ image: "current_image" });
    expect("reaction" in built.body.questions).toBe(false);
    expect("sticker" in built.body.questions).toBe(false);
  });

  it("ignores legacy interactionStyle and observeSocial fields when sanitizing and resolving config", () => {
    const patch = sanitizeJevPatch({
      interactionStyle: "lively",
      observeSocial: true,
      aliases: ["阿甲"],
      directThreshold: 0.42,
    });
    expect(patch).toEqual({ aliases: ["阿甲"], directThreshold: 0.42 });
    const resolved = resolveJevConfig(
      { interactionStyle: "quiet", observeSocial: true, banterThreshold: 0.85 },
      { interactionStyle: "lively", observeSocial: false, aliases: ["阿甲"] },
    );
    expect(resolved.banterThreshold).toBe(0.85);
    expect(resolved.aliases).toEqual(["阿甲"]);
    expect("interactionStyle" in resolved).toBe(false);
    expect("observeSocial" in resolved).toBe(false);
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

    const first = stickers.create({ name: "叹气表情", tags: ["叹气", "无语", "累了"], usageHint: "无语、累了", dataBase64: `data:image/png;base64,${PNG_1X1_B64}` });
    expect(first.created).toBe(true);
    const dup = stickers.create({ name: "重复图", tags: ["重复"], dataBase64: PNG_1X1_B64, appId: "cli_a", imageKey: "img_a" });
    expect(dup.created).toBe(false);
    expect(dup.sticker.id).toBe(first.sticker.id);
    expect(stickers.getKeys(first.sticker.id, "cli_a")).toEqual({ imageKey: "img_a" });

    const second = stickers.create({ name: "稳步推进", tags: ["稳了", "收到"], usageHint: "稳了、顺利", stickerFileKey: "file_demo_1", appId: "cli_a" });
    expect(stickers.match("稳步推进")?.id).toBe(second.sticker.id);
    expect(stickers.match("累了")?.id).toBe(first.sticker.id);
    expect(stickers.match("完全不存在的词")).toBeUndefined();

    const updated = stickers.update(first.sticker.id, { tags: ["叹气", "太累了"] });
    expect(updated.tags).toEqual(["叹气", "太累了"]);
    stickers.remove(second.sticker.id);
    expect(stickers.list()).toHaveLength(1);
  });
});

describe("FeishuModule Jev mode & atomic tools", () => {
  it("feeds recent context to Jev, wakes on thanks and consecutive banter without direct social sends or rate limits, and preserves atomic tools", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "feishu-jev-"));
    const store = new CoreStore(dir, randomBytes(32), "synthetic");
    const botId = store.createBot("助手甲", "测试助手");
    let seq = 0;
    const sent: Array<{ method: string; path: string; body: Record<string, unknown> }> = [];
    const jevCalls: JevJudgeInput[] = [];
    let nextScores: JevAssessment = { ...quietAssessment, needsAnswer: 0.95 };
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
          return { data: { items: [{ member_id: "ou_alice", name: "成员甲" }, { member_id: "ou_bob", name: "成员乙" }] } };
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
    store.run("INSERT INTO feishu_group_settings(app_id,chat_id,name,kind,trigger,reply_in_thread,context,in_group,version,refreshed_at,updated_at) VALUES('cli_jev','oc_demo','测试讨论群','group','jev',0,'',1,1,?,?)", Date.now(), Date.now());
    channel.claimGroup({ appId: "cli_jev", chatId: "oc_demo", actorOpenId: "ou_owner" });
    channel.saveGroup({ id: connectorId, chatId: "oc_demo", trigger: "jev", replyInThread: false, context: "", version: 1, jevConfig: { aliases: ["阿甲"], jevContextCount: 5, botContextCount: 8 } });

    // Seed 6 prior short/ignored messages; Jev must only receive the latest 5.
    for (let i = 1; i <= 6; i++) {
      channel.receiveMessage("cli_jev", messageEvent({ appId: "cli_jev", messageId: `om_pre_${i}`, chatId: "oc_demo", chatType: "group", senderOpenId: "ou_alice", content: JSON.stringify({ text: "嗯" }) }));
      await settle();
    }
    expect(send).not.toHaveBeenCalled();

    // Message 7 triggers Jev with 5 recent context messages and resolved member names.
    channel.receiveMessage("cli_jev", messageEvent({ appId: "cli_jev", messageId: "om_help_1", chatId: "oc_demo", chatType: "group", senderOpenId: "ou_bob", content: JSON.stringify({ text: "大家帮忙看看这条报错日志" }) }));
    await settle();
    expect(jevCalls).toHaveLength(1);
    expect(jevCalls[0].recentMessages).toHaveLength(5);
    expect(jevCalls[0].currentMessage.sender).toBe("成员乙");
    expect("stickers" in jevCalls[0]).toBe(false);
    expect(send).toHaveBeenCalledTimes(1);
    expect(store.get("SELECT state,trigger_reason FROM personal_feishu_messages WHERE message_id='om_help_1'"))
      .toEqual({ state: "routed", trigger_reason: "group_help" });

    // Atomic tools: send standalone text with @mention, add reaction, and send sticker.
    const { sticker } = channel.stickers.create({ name: "稳步推进", tags: ["稳了"], usageHint: "稳了", dataBase64: PNG_1X1_B64 });
    const exec = (taskId: string, tool: string, parameters: Record<string, unknown>) =>
      channel.execute({ id: `call-${taskId}-${tool}`, task_id: taskId }, { action: "connector.call", connectorId, connectorVersion: 1, tool, parameters }, async () => {});
    await exec("task-1", "feishu_send", { content: "已收到", format: "text", mentions: ["成员乙"] });
    await exec("task-1", "feishu_react", { emoji_type: "THUMBSUP" });
    await exec("task-1", "feishu_sticker", { query: "稳了", reply_to: "om_help_1" });
    expect(sent[0]).toMatchObject({ path: "/open-apis/im/v1/messages?receive_id_type=chat_id", body: { msg_type: "text", content: JSON.stringify({ text: '<at user_id="ou_bob">成员乙</at> 已收到' }) } });
    expect(sent[1]).toMatchObject({ path: "/open-apis/im/v1/messages/om_help_1/reactions", body: { reaction_type: { emoji_type: "THUMBSUP" } } });
    expect(sent[2]).toMatchObject({ path: "/open-apis/im/v1/messages/om_help_1/reply", body: { msg_type: "image", content: JSON.stringify({ image_key: "img_uploaded_1" }) } });
    expect(channel.stickers.get(sticker.id)?.useCount).toBe(1);

    await exec("task-1", "feishu_send", { content: "@ou_demo **看这里**", mentions: ["ou_demo"], reply_to: "om_help_1", reply_in_thread: true });
    expect(sent[3]).toMatchObject({ path: "/open-apis/im/v1/messages/om_help_1/reply", body: { msg_type: "post", reply_in_thread: true } });
    expect(JSON.parse(String(sent[3].body.content))).toEqual({
      zh_cn: { content: [[{ tag: "md", text: '<at user_id="ou_demo">ou_demo</at> **看这里**' }]] },
    });
    await exec("task-1", "feishu_send", { content: "- 甲\n- 乙", format: "post", mentions: ["ou_demo"] });
    expect(JSON.parse(String(sent[4].body.content))).toEqual({
      zh_cn: { content: [[{ tag: "md", text: '<at user_id="ou_demo">ou_demo</at>\n- 甲\n- 乙' }]] },
    });
    await exec("task-1", "feishu_send", { content: "**汇报**", format: "card" });
    expect(sent[5].body.msg_type).toBe("interactive");
    const oversize = await exec("task-1", "feishu_send", { content: "**汇报**\n" + "字".repeat(11_000) });
    expect(oversize).toMatchObject({ isError: true });
    expect(sent).toHaveLength(6);

    // Fallback reply on onPublished must be suppressed because task-1 already took atomic Feishu actions.
    const taskSession = store.get("SELECT id FROM user_sessions LIMIT 1")!;
    const createTaskRow = (taskId: string) => {
      const taskConversation = store.createConversation(botId, `conv-${taskId}`);
      store.run("INSERT INTO tasks(id,workspace_id,owner_user_id,conversation_id,bot_id,initiated_by_session_id,authorized_session_id,objective,status,legacy_max_model_calls,legacy_max_tool_calls,legacy_token_budget,legacy_deadline_at,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        taskId, store.workspace, store.owner, taskConversation, botId, taskSession.id, taskSession.id, "fixture", "queued", 1, 1, 1, Date.now() + 1, Date.now());
    };
    const beforeCount = sent.length;
    createTaskRow("task-1");
    store.run("INSERT INTO agent_messages(id,bot_id,workspace_id,owner_user_id,seq,role,kind,content,task_id,source_key,created_at) VALUES('pub-1',?,?,?,1,'assistant','message','内部收尾总结','task-1','answer:1',?)", botId, store.workspace, store.owner, Date.now());
    channel.onPublished(botId, { messageId: "pub-1" });
    await settle();
    expect(sent).toHaveLength(beforeCount);

    // Dynamically raise banterThreshold to 0.95 via saveGroup and verify 0.85 is now ignored.
    nextScores = { ...quietAssessment, banter: 0.85 };
    channel.saveGroup({ id: connectorId, chatId: "oc_demo", trigger: "jev", replyInThread: false, context: "", version: 2, jevConfig: { banterThreshold: 0.95 } });
    channel.receiveMessage("cli_jev", messageEvent({ appId: "cli_jev", messageId: "om_banter_low", chatId: "oc_demo", chatType: "group", senderOpenId: "ou_bob", content: JSON.stringify({ text: "测试一句普通玩笑" }) }));
    await settle();
    expect(send).toHaveBeenCalledTimes(1);
    const decisions = channel.jevDecisions({ id: connectorId, chatId: "oc_demo", limit: 10 });
    expect(decisions[0]).toMatchObject({ messageId: "om_banter_low", outcome: "ignored", reason: "below_threshold", banter: 0.85 });

    // Restore default banterThreshold and add a sticker; Jev must still only wake Bot and never send reactions or stickers directly.
    channel.saveGroup({ id: connectorId, chatId: "oc_demo", trigger: "jev", replyInThread: false, context: "", version: 3, jevConfig: { banterThreshold: 0.81 } });
    channel.stickers.create({ name: "笑脸表情", tags: ["开心"], stickerFileKey: "file_smile", appId: "cli_jev" });

    const receive = (messageId: string, text: string, mentions?: unknown[]) =>
      channel.receiveMessage("cli_jev", messageEvent({ appId: "cli_jev", messageId, chatId: "oc_demo", chatType: "group", senderOpenId: "ou_bob", content: JSON.stringify({ text }), ...(mentions ? { mentions } : {}) }));
    const latest = () => channel.jevDecisions({ id: connectorId, chatId: "oc_demo", limit: 1 })[0];
    const sentBeforeJev = sent.length;

    // Thank-you message wakes Bot instead of Jev sending a direct reaction.
    nextScores = { ...quietAssessment, followup: 0.96, recipient: { value: "assistant", probability: 0.95 } };
    receive("om_thanks", "谢谢");
    await settle();
    expect(send).toHaveBeenCalledTimes(2);
    expect(store.get("SELECT state,trigger_reason FROM personal_feishu_messages WHERE message_id='om_thanks'"))
      .toEqual({ state: "routed", trigger_reason: "followup" });
    expect(latest()).toMatchObject({
      messageId: "om_thanks",
      outcome: "allowed",
      reason: "followup",
      followup: 0.96,
      interaction: { decision: { wake: true, reason: "followup" } },
    });
    expect(sent).toHaveLength(sentBeforeJev);

    // Atomic feishu_silence tool suppresses fallback reply for task-2.
    const silenced = await exec("task-2", "feishu_silence", { reason: "无需回复" });
    expect(JSON.parse(String(silenced.text ?? ""))).toEqual({ ok: true, silent: true });
    createTaskRow("task-2");
    store.run("INSERT INTO agent_messages(id,bot_id,workspace_id,owner_user_id,seq,role,kind,content,task_id,source_key,created_at) VALUES('pub-2',?,?,?,2,'assistant','message','静默收尾','task-2','answer:2',?)", botId, store.workspace, store.owner, Date.now());
    channel.onPublished(botId, { messageId: "pub-2" });
    await settle();
    expect(sent).toHaveLength(sentBeforeJev);

    // Three consecutive banter messages all wake Bot with no rate limit and zero direct Feishu requests.
    for (const [index, banter] of [0.88, 0.81, 0.93].entries()) {
      const msgId = `om_banter_${index + 1}`;
      nextScores = { ...quietAssessment, banter };
      receive(msgId, `测试玩笑第 ${index + 1} 条`);
      await settle();
      expect(store.get("SELECT state,trigger_reason FROM personal_feishu_messages WHERE message_id=?", msgId))
        .toEqual({ state: "routed", trigger_reason: "banter" });
      expect(latest()).toMatchObject({ messageId: msgId, outcome: "allowed", reason: "banter", banter });
    }
    expect(send).toHaveBeenCalledTimes(5);
    expect(sent).toHaveLength(sentBeforeJev);
    expect(jevCalls.every((call) => !("stickers" in call))).toBe(true);

    // Explicit silence request suppresses even when Bot is @mentioned.
    nextScores = { ...quietAssessment, wantsSilence: 0.96, needsAnswer: 0.02 };
    receive("om_no_reply", "@_bot 不用回复这条", [{ key: "@_bot", id: { open_id: "ou_bot" }, name: "助手甲" }]);
    await settle();
    expect(send).toHaveBeenCalledTimes(5);
    expect(latest()).toMatchObject({ messageId: "om_no_reply", outcome: "ignored", reason: "no_reply_requested" });
    expect(sent).toHaveLength(sentBeforeJev);
  });

  it("reads and saves configs containing legacy fields and preserves historical decision records", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "feishu-jev-legacy-"));
    const store = new CoreStore(dir, randomBytes(32), "synthetic");
    const botId = store.createBot("助手甲", "测试助手");
    const agents = { send: vi.fn(), createTopic: vi.fn(), publish: vi.fn() } as unknown as AgentModule;
    const runtime = { taskRoot: (id: string) => id } as unknown as TaskRuntime;
    const channel = new FeishuModule(store, () => {}, agents, runtime, {
      registerApp: async () => { throw new Error("unused"); },
    });
    cleanups.push(async () => { await channel.close(); store.close(); rmSync(dir, { recursive: true, force: true }); });

    const connectorId = "conn-legacy";
    store.insert("personal_connectors", { id: connectorId, kind: "feishu", ...store.scope(), name: "飞书", url: "https://open.feishu.cn", transport: "http", enabled: 1, version: 1, credential: null, tools_json: JSON.stringify(feishuTools), created_at: Date.now() });
    store.insert("personal_feishu_apps", { connector_id: connectorId, app_id: "cli_legacy", brand: "feishu", app_secret: "", owner_open_id: "ou_owner", bot_id: botId, bot_open_id: "ou_bot", connection: "idle", created_at: Date.now() });
    store.run(
      "INSERT INTO feishu_jev_settings(id,config_json,version,updated_at) VALUES(1,?,1,?)",
      JSON.stringify({ interactionStyle: "lively", observeSocial: true, banterThreshold: 0.84 }),
      Date.now(),
    );
    store.run(
      "INSERT INTO feishu_group_settings(app_id,chat_id,name,kind,trigger,reply_in_thread,context,jev_config_json,in_group,version,refreshed_at,updated_at) VALUES('cli_legacy','oc_legacy','旧配置群','group','jev',0,'',?,1,1,?,?)",
      JSON.stringify({ interactionStyle: "quiet", observeSocial: true, aliases: ["阿甲"] }),
      Date.now(),
      Date.now(),
    );

    const defaults = channel.jevDefaults();
    expect(defaults.config.banterThreshold).toBe(0.84);
    expect("interactionStyle" in defaults.config).toBe(false);
    expect("observeSocial" in defaults.config).toBe(false);

    const effective = channel.effectiveJevConfig("cli_legacy", "oc_legacy");
    expect(effective.aliases).toEqual(["阿甲"]);
    expect(effective.banterThreshold).toBe(0.84);
    expect("interactionStyle" in effective).toBe(false);
    expect("observeSocial" in effective).toBe(false);

    const listed = await channel.groups({ id: connectorId });
    expect(listed.groups[0]?.jevConfig?.aliases).toEqual(["阿甲"]);
    expect("interactionStyle" in (listed.groups[0]?.jevConfig ?? {})).toBe(false);
    expect("observeSocial" in (listed.groups[0]?.jevConfig ?? {})).toBe(false);

    // Old clients submitting interactionStyle / observeSocial must still save cleanly.
    const savedGroup = channel.saveGroup({
      id: connectorId,
      chatId: "oc_legacy",
      trigger: "jev",
      replyInThread: false,
      context: "",
      version: 1,
      jevConfig: { interactionStyle: "natural", observeSocial: true, directThreshold: 0.42 },
    });
    expect(savedGroup?.jevConfig?.directThreshold).toBe(0.42);
    expect("interactionStyle" in (savedGroup?.jevConfig ?? {})).toBe(false);
    expect("observeSocial" in (savedGroup?.jevConfig ?? {})).toBe(false);
    const storedGroupJson = JSON.parse(String(store.get("SELECT jev_config_json FROM feishu_group_settings WHERE app_id='cli_legacy' AND chat_id='oc_legacy'")?.jev_config_json));
    expect(storedGroupJson).toEqual({ aliases: ["阿甲"], directThreshold: 0.42 });

    const savedDefaults = channel.saveJevDefaults({
      version: 1,
      config: { interactionStyle: "quiet", observeSocial: true, banterThreshold: 0.88 },
    });
    expect(savedDefaults.config.banterThreshold).toBe(0.88);
    expect("interactionStyle" in savedDefaults.config).toBe(false);
    expect("observeSocial" in savedDefaults.config).toBe(false);

    // Historical feishu_jev_decisions rows with legacy outcome / interaction_json remain readable.
    store.insert("feishu_jev_decisions", {
      id: "dec_hist_1",
      app_id: "cli_legacy",
      chat_id: "oc_legacy",
      message_id: "om_hist_legacy",
      sender_name: "成员甲",
      preview: "谢谢",
      outcome: "sent",
      reason: "social_ack",
      named: 0.1,
      followup: 0.92,
      banter: 0.05,
      interaction_json: JSON.stringify({ decision: { action: "react", reason: "social_ack", emoji: "HEART" }, style: "natural" }),
      error: null,
      created_at: Date.now(),
    });
    const history = channel.jevDecisions({ id: connectorId, chatId: "oc_legacy", limit: 10 });
    expect(history).toHaveLength(1);
    expect(history[0]).toMatchObject({
      messageId: "om_hist_legacy",
      outcome: "sent",
      reason: "social_ack",
      followup: 0.92,
      interaction: { decision: { action: "react", emoji: "HEART" }, style: "natural" },
    });
  });

  it("gives the Bot identical Feishu prompts and thread-scoped recentMessages under jev and other triggers", async () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "feishu-prompt-parity-"));
    const store = new CoreStore(dir, randomBytes(32), "synthetic");
    const runtime = new TaskRuntime(store, () => {});
    const botId = store.createBot("助手甲", "测试助手");
    const session = store.get("SELECT id FROM user_sessions LIMIT 1")!;
    let seq = 0;
    const send = vi.fn((_bot: string, text: string, _client: string, _session: string, options: { conversationId?: string; newConversation?: boolean; audience?: string; sourceContext?: Record<string, unknown> }) => {
      const taskId = `task-${++seq}`;
      let conversationId = options.conversationId;
      if (!conversationId) {
        conversationId = store.createConversation(botId, `conv-${seq}`);
        store.run(
          "INSERT INTO agent_topics(conversation_id,bot_id,audience,source_context,created_at) VALUES(?,?,?,?,?)",
          conversationId,
          botId,
          options.audience === "public" ? "public" : "private",
          JSON.stringify(options.sourceContext ?? {}),
          Date.now(),
        );
      }
      store.run(
        "INSERT INTO tasks(id,workspace_id,owner_user_id,conversation_id,bot_id,initiated_by_session_id,authorized_session_id,objective,status,legacy_max_model_calls,legacy_max_tool_calls,legacy_token_budget,legacy_deadline_at,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        taskId, store.workspace, store.owner, conversationId, botId, session.id, session.id, text, "queued", 1, 1, 1, Date.now() + 1, Date.now(),
      );
      store.run("INSERT INTO agent_task_links(task_id,bot_id,origin,source_key) VALUES(?,?,?,?)", taskId, botId, "owner", `owner-task:${taskId}`);
      return { taskId, conversationId, messageId: `in-${seq}` };
    });
    const agents = { send, createTopic: vi.fn(), publish: vi.fn() } as unknown as AgentModule;
    let nextScores: JevAssessment = { ...quietAssessment, banter: 0.92 };
    const channel = new FeishuModule(store, () => {}, agents, runtime, {
      registerApp: async () => { throw new Error("unused"); },
      sendRequest: async () => ({ data: { items: [] } }),
      jevDecider: async () => nextScores,
    });
    cleanups.push(async () => { await channel.close(); await runtime.close(); store.close(); rmSync(dir, { recursive: true, force: true }); });

    const connectorId = "conn-parity";
    store.insert("personal_connectors", { id: connectorId, kind: "feishu", ...store.scope(), name: "飞书", url: "https://open.feishu.cn", transport: "http", enabled: 1, version: 1, credential: null, tools_json: JSON.stringify(feishuTools), created_at: Date.now() });
    store.insert("personal_feishu_apps", { connector_id: connectorId, app_id: "cli_parity", brand: "feishu", app_secret: "", owner_open_id: "ou_owner", bot_id: botId, bot_open_id: "ou_bot", connection: "connected", created_at: Date.now() });
    store.run("INSERT INTO feishu_users(app_id,open_id,name,updated_at) VALUES('cli_parity','ou_alice','成员甲',?)", Date.now());

    const seedGroup = (chatId: string, trigger: string) => {
      const ts = Date.now() - 10_000;
      store.run(
        "INSERT INTO feishu_group_settings(app_id,chat_id,name,kind,trigger,reply_in_thread,context,in_group,version,refreshed_at,updated_at) VALUES('cli_parity',?,'测试对比群','group',?,0,'统一群约定',1,1,?,?)",
        chatId, trigger, ts, ts,
      );
      channel.claimGroup({ appId: "cli_parity", chatId, actorOpenId: "ou_owner" });
      store.run(
        "INSERT INTO feishu_chat_history(app_id,chat_id,message_id,sender_open_id,sender_name,is_bot,msg_type,text_content,parent_id,root_id,thread_id,mentions_json,created_at) VALUES('cli_parity',?,'om_hist_main','ou_alice','成员甲',0,'text','主群背景',NULL,NULL,NULL,'[]',?)",
        chatId, ts + 1,
      );
      store.run(
        "INSERT INTO feishu_chat_history(app_id,chat_id,message_id,sender_open_id,sender_name,is_bot,msg_type,text_content,parent_id,root_id,thread_id,mentions_json,created_at) VALUES('cli_parity',?,'om_hist_other','ou_alice','成员甲',0,'text','其他话题消息',NULL,'om_other_root','omt_other','[]',?)",
        chatId, ts + 2,
      );
      store.run(
        "INSERT INTO feishu_chat_history(app_id,chat_id,message_id,sender_open_id,sender_name,is_bot,msg_type,text_content,parent_id,root_id,thread_id,mentions_json,created_at) VALUES('cli_parity',?,'om_thread_root','ou_alice','成员甲',0,'text','当前话题首帖',NULL,'om_thread_root','omt_cur','[]',?)",
        chatId, ts + 3,
      );
      store.run(
        "INSERT INTO feishu_chat_history(app_id,chat_id,message_id,sender_open_id,sender_name,is_bot,msg_type,text_content,parent_id,root_id,thread_id,mentions_json,created_at) VALUES('cli_parity',?,'om_hist_cur','ou_alice','成员甲',0,'text','当前话题跟帖','om_thread_root','om_thread_root','omt_cur','[]',?)",
        chatId, ts + 4,
      );
    };
    seedGroup("oc_jev", "jev");
    seedGroup("oc_ambient", "ambient");
    seedGroup("oc_always", "always");

    const extractFeishuMessage = (volatilePrompt: string) => {
      const line = volatilePrompt.split("\n").find((entry) => entry.startsWith("当前话题上下文："));
      expect(line).toBeDefined();
      return (JSON.parse(line!.slice("当前话题上下文：".length)) as {
        feishuMessage: { triggerReason?: string; recentMessages?: Array<{ messageId: string }> };
      }).feishuMessage;
    };

    // Main-chat message under jev (banter) vs ambient: identical system prompt & main-chat-scoped recentMessages.
    channel.receiveMessage("cli_parity", messageEvent({ appId: "cli_parity", messageId: "om_main_jev", chatId: "oc_jev", chatType: "group", senderOpenId: "ou_alice", content: JSON.stringify({ text: "测试同一条群消息" }) }));
    channel.receiveMessage("cli_parity", messageEvent({ appId: "cli_parity", messageId: "om_main_amb", chatId: "oc_ambient", chatType: "group", senderOpenId: "ou_alice", content: JSON.stringify({ text: "测试同一条群消息" }) }));
    await settle();
    const jevMainTask = String(store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_main_jev'")?.task_id);
    const ambMainTask = String(store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_main_amb'")?.task_id);
    const jevMainParts = runtime.promptParts(jevMainTask, { consumeJobHint: false });
    const ambMainParts = runtime.promptParts(ambMainTask, { consumeJobHint: false });
    expect(jevMainParts.systemPrompt).toBe(ambMainParts.systemPrompt);
    expect(jevMainParts.systemPrompt).toContain("飞书交互规范");
    expect(jevMainParts.systemPrompt).toContain("统一群约定");
    expect(jevMainParts.systemPrompt).not.toContain("插科打诨");
    expect(jevMainParts.systemPrompt).not.toContain("本轮需要实质回应");
    const jevMainMsg = extractFeishuMessage(jevMainParts.volatilePrompt);
    const ambMainMsg = extractFeishuMessage(ambMainParts.volatilePrompt);
    expect(jevMainMsg.triggerReason).toBe("banter");
    expect(ambMainMsg.triggerReason).toBe("ambient");
    expect(jevMainMsg.recentMessages?.map((m) => m.messageId)).toEqual(["om_hist_main"]);
    expect(ambMainMsg.recentMessages?.map((m) => m.messageId)).toEqual(["om_hist_main"]);

    // Thread message under jev (followup) vs always (@mention): identical system prompt & thread-scoped recentMessages.
    nextScores = { ...quietAssessment, followup: 0.9 };
    channel.receiveMessage("cli_parity", messageEvent({ appId: "cli_parity", messageId: "om_thr_jev", chatId: "oc_jev", chatType: "group", senderOpenId: "ou_alice", rootId: "om_thread_root", threadId: "omt_cur", content: JSON.stringify({ text: "测试话题内消息" }) }));
    channel.receiveMessage("cli_parity", messageEvent({ appId: "cli_parity", messageId: "om_thr_always", chatId: "oc_always", chatType: "group", senderOpenId: "ou_alice", rootId: "om_thread_root", threadId: "omt_cur", content: JSON.stringify({ text: "@_bot 测试话题内消息" }), mentions: [{ key: "@_bot", id: { open_id: "ou_bot" }, name: "助手甲" }] }));
    await settle();
    const jevThrTask = String(store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_thr_jev'")?.task_id);
    const alwaysThrTask = String(store.get("SELECT task_id FROM personal_feishu_messages WHERE message_id='om_thr_always'")?.task_id);
    const jevThrParts = runtime.promptParts(jevThrTask, { consumeJobHint: false });
    const alwaysThrParts = runtime.promptParts(alwaysThrTask, { consumeJobHint: false });
    expect(jevThrParts.systemPrompt).toBe(alwaysThrParts.systemPrompt);
    expect(jevThrParts.systemPrompt).toBe(jevMainParts.systemPrompt);
    const jevThrMsg = extractFeishuMessage(jevThrParts.volatilePrompt);
    const alwaysThrMsg = extractFeishuMessage(alwaysThrParts.volatilePrompt);
    expect(jevThrMsg.triggerReason).toBe("followup");
    expect(alwaysThrMsg.triggerReason).toBe("mention");
    expect(jevThrMsg.recentMessages?.map((m) => m.messageId)).toEqual(["om_thread_root", "om_hist_cur"]);
    expect(alwaysThrMsg.recentMessages?.map((m) => m.messageId)).toEqual(["om_thread_root", "om_hist_cur"]);
  });
});
