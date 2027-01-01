import { expect, it } from "vitest";
import { classifyErrorBrief, extractReplyLead, isJunkBriefText, replyText, requestText } from "./cli-turn-text.ts";

it.each([
  ["修复登录页", "修复登录页"],
  ['<!-- nexagent-team:{"kind":"report","heading":"codex-2 · 实现","subtitle":"去掉主会话改文件的拦截"} -->\n'
    + "[NexAgent team] From codex-2 · report · 去掉主会话改文件的拦截\n\n已完成。", "codex-2 汇报 · 去掉主会话改文件的拦截"],
  // An older device clipped the card's JSON; the fields that survived still say what it was.
  ['<!-- nexagent-team:{"kind":"followup","heading":"主会话 → Codex · 实现","subtitle":"跟进要求 · 会话时', "跟进 · 会话时"],
  ["[NexAgent] The lead assigned you a task. Run `nex task` and follow it.", "接到任务"],
  ["[NexAgent] You have 2 new team messages. Run `nex inbox`.", "查看团队消息"],
  ["# Files mentioned by the user:\n\n## a.png: C:\\tmp\\a.png\n\n## My request for Codex:\n把按钮改成蓝色\n", "把按钮改成蓝色"],
  ["\n# Response annotations:\nEach item contains text selected", ""],
  ["<persona-context>\n实时快照", ""],
  ["<command-message>compact</command-message>\n<command-name>/compact</command-name>\n<command-args></command-args>", "/compact"],
  ["引用「没动的几个残留进程」\n注释：清理掉", "清理掉 · 没动的几个残留进程"],
  ["派给codex做吧\n\n引用「开关」\n注释：可以", "派给codex做吧"],
  ["引用「任务说明里有一句", ""],
  ["看下这个怎么优化？\n\n![截图.png](https://example.com/a.png)", "看下这个怎么优化？"],
  ['<codex_internal_context source="user_goal">\nUser set the goal: "建一个商城 MVP"\nUser set goal status: "active".\n</codex_internal_context>', "目标 · 建一个商城 MVP"],
])("keeps the request of %j", (raw, clean) => expect(requestText(raw)).toBe(clean));

it("keeps a stored reply only from its first whole line", () => {
  expect(replyText("已修复登录页的空指针。还有一处。")).toBe("已修复登录页的空指针。还有一处。");
  // The ledger keeps the last 400 characters: the cut line, tables and headings say nothing alone.
  const clipped = ("开头被截掉的半句话。" + "| a | b |\n".repeat(40) + "\n**还没做的**\n- Claude 那次没出卡片，原因出在 hook 连接。").slice(-400);
  expect(replyText(clipped)).toBe("Claude 那次没出卡片，原因出在 hook 连接。");
  expect(replyText("好".repeat(400))).toBe("");
});

it("extracts the first meaningful sentence from full replies while skipping headings, tables, code and hollow openers", () => {
  expect(extractReplyLead([
    "好的，收到。",
    "## 修改总结",
    "| 文件 | 改动 |",
    "| --- | --- |",
    "| a.ts | 修复 |",
    "```ts",
    "const x = 1;",
    "```",
    "已完成 Redis 滑动窗口限流修复。补充了 6 条单测。",
  ].join("\n"))).toBe("已完成 Redis 滑动窗口限流修复。");

  expect(extractReplyLead("收到，已修复 `SessionList.tsx` 的截断顺序。其余保持不变。")).toBe("已修复 SessionList.tsx 的截断顺序。");
  expect(extractReplyLead("好的，收到，已完成侧边栏摘要修复。")).toBe("已完成侧边栏摘要修复。");
  expect(extractReplyLead("OK, done.")).toBeUndefined();
  expect(extractReplyLead("好的。\n已完成。")).toBeUndefined();
  expect(extractReplyLead("Authorization: Bearer sk-1234567890abcdef1234567890abcdef")).toBeUndefined();

  // UTF-16 code unit contract (<= 120 UTF-16 units, never splitting a surrogate pair).
  const exact60Emoji = "🚀".repeat(60);
  expect(exact60Emoji.length).toBe(120);
  expect(extractReplyLead(exact60Emoji)).toBe(exact60Emoji);

  const emoji65 = extractReplyLead("🚀".repeat(65))!;
  expect(emoji65.length).toBeLessThanOrEqual(120);
  expect(emoji65).toBe("🚀".repeat(59) + "…");

  // 119 Han + 1 astral emoji = 120 code points but 121 UTF-16 code units -> must clip to <= 120 UTF-16 units.
  const han119Emoji = "汉".repeat(119) + "🟢";
  expect(Array.from(han119Emoji)).toHaveLength(120);
  expect(han119Emoji.length).toBe(121);
  const clippedHan119 = extractReplyLead(han119Emoji)!;
  expect(clippedHan119.length).toBe(120);
  expect(clippedHan119).toBe("汉".repeat(119) + "…");

  const han118EmojiChar = "汉".repeat(118) + "🟢字";
  const clippedBoundary = extractReplyLead(han118EmojiChar)!;
  expect(clippedBoundary.length).toBeLessThanOrEqual(120);
  expect(clippedBoundary).toBe("汉".repeat(118) + "…");
});

it("splits sentences before dropping colon-ending intros and skips dangling fragments left after removing code or URLs", () => {
  expect(extractReplyLead([
    "你这边的节点服务已经准备好。我还确认到本机已有：",
    "- 客户端配置指向 `https://example.com/pool`",
  ].join("\n"))).toBe("你这边的节点服务已经准备好。");

  expect(extractReplyLead([
    "我还确认到本机已有：",
    "- 客户端配置指向 `/etc/demo/client.conf`",
    "- 参考链接 https://example.com/docs",
    "- 已完成本地节点健康检查并通过。",
  ].join("\n"))).toBe("已完成本地节点健康检查并通过。");

  expect(extractReplyLead("已完成登录限流改造（详见 https://example.com/pr/1）。")).toBe("已完成登录限流改造。");
});

it("classifies error briefs, joins short (<10 char) sentences, and rejects junk tokens", () => {
  expect(classifyErrorBrief("API Error: 403 Request not allowed")).toBe("出错了 · 403");
  expect(classifyErrorBrief("There's an issue with the selected model (claude-opus-4-6). It may not exist or you may not have access to it.")).toBe("模型不可用");
  expect(classifyErrorBrief("Error: unknown failure")).toBe("出错了");
  expect(classifyErrorBrief("模型服务的额度已用完")).toBe("额度不足");
  expect(classifyErrorBrief("模型服务返回 502")).toBe("出错了 · 502");

  // Counter-examples: normal Chinese conclusions discussing errors must NEVER be misclassified as errors.
  expect(classifyErrorBrief("已修复 API Error: 403 的代理配置并恢复。")).toBeNull();
  expect(classifyErrorBrief("请求超时，原因是上游超时设为 5 秒，已改成 30 秒。")).toBeNull();
  expect(classifyErrorBrief("模型不可用，已切换为备用模型并验证通过。")).toBeNull();
  expect(classifyErrorBrief("权限不足，已补齐目录权限并恢复正常。")).toBeNull();
  expect(classifyErrorBrief("认证失败，已刷新凭证重新登录成功。")).toBeNull();
  expect(classifyErrorBrief("请求被拒：已排查是 WAF 规则误拦，现已放行。")).toBeNull();

  expect(isJunkBriefText("MINI_ROUND2")).toBe(true);
  expect(isJunkBriefText("mini_round2")).toBe(true);
  expect(isJunkBriefText("round2")).toBe(true);
  expect(isJunkBriefText("foo-bar")).toBe(true);
  expect(isJunkBriefText("fooBar")).toBe(true);
  expect(isJunkBriefText("PONG!")).toBe(true);
  expect(isJunkBriefText("回复 MINI_ROUND2")).toBe(true);
  expect(isJunkBriefText("测试一下")).toBe(true);
  expect(isJunkBriefText("Fixed")).toBe(false);
  expect(isJunkBriefText("Ready")).toBe(false);
  expect(isJunkBriefText("Merged")).toBe(false);
  expect(isJunkBriefText("Fixed login bug")).toBe(false);
  expect(isJunkBriefText("已完成接口限流改造")).toBe(false);

  // Counter-examples: normal Chinese conclusions must NEVER be dropped as junk/echo tokens.
  expect(isJunkBriefText("测试通过")).toBe(false);
  expect(isJunkBriefText("测试完成，全部用例已绿。")).toBe(false);
  expect(isJunkBriefText("连通性测试通过，延迟 42ms。")).toBe(false);
  expect(isJunkBriefText("回复逻辑已修复，不再丢消息。")).toBe(false);
  expect(isJunkBriefText("输出格式已统一为 JSON。")).toBe(false);

  expect(extractReplyLead("API Error: 403 Request not allowed")).toBe("出错了 · 403");
  expect(extractReplyLead("MINI_ROUND2")).toBeUndefined();
  expect(extractReplyLead("能调通。把下游 base_url 指向本地网关地址就可以直接连通。"))
    .toBe("能调通。把下游 base_url 指向本地网关地址就可以直接连通。");
  expect(extractReplyLead("能调通。\n把下游 base_url 指向本地网关地址就可以直接连通。"))
    .toBe("能调通。把下游 base_url 指向本地网关地址就可以直接连通。");
  expect(extractReplyLead("测试通过。32 条单测全部绿了。"))
    .toBe("测试通过。32 条单测全部绿了。");
  expect(extractReplyLead("请求超时，原因是上游设为 5 秒，已改成 30 秒。"))
    .toBe("请求超时，原因是上游设为 5 秒，已改成 30 秒。");
});
