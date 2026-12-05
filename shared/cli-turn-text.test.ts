import { expect, it } from "vitest";
import { replyText, requestText } from "./cli-turn-text.ts";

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
