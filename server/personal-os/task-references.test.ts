import { describe, expect, it } from "vitest";
import { plainText, taskReferences } from "./task-references.ts";

const call = (tool_name: string, result: unknown, args: unknown = {}, status = "succeeded") =>
  ({ tool_name, status, result_json: JSON.stringify(result), arguments_json: JSON.stringify(args) });

describe("references of a reply", () => {
  it("cards memories, knowledge documents, archives and earlier messages from a memory search", () => {
    const refs = taskReferences([call("memory.search", {
      semantic: { facts: [{ ref: "personal:m1", text: "评审会定在周五下午。之后改到下周一。", updatedAt: 5 }] },
      documents: [{ id: "d1", title: "## 评审清单", content: "# 评审清单\n\n- **截图**\n- 交互说明" }],
      episodes: [{ title: "上周的评审", content: "讨论了深色模式。", endedAt: 7 }],
      messages: [{ role: "user", content: "评审会别太晚", created_at: 10 }, { role: "user", content: "上次评审会定了什么？", created_at: 100 }],
    })], 50)!;
    expect(refs.total).toBe(4);
    expect(refs.items.map(item => [item.kind, item.title, item.source, item.target])).toEqual([
      ["memory", "评审会定在周五下午。", "长期记忆", "memory:m1"],
      ["document", "评审清单", "知识库", "document:d1"],
      ["episode", "上周的评审", "会话归档", undefined],
      ["message", "你说过", "聊天记录", undefined],
    ]);
    expect(refs.items[1].excerpt).toBe("评审清单 - 截图 - 交互说明");
    expect(refs.items[1].chars).toBe("# 评审清单\n\n- **截图**\n- 交互说明".length);
  });

  it("cards a read document, a read attachment and a fetched page, and skips failures", () => {
    const refs = taskReferences([
      call("memory.read", { id: "d2", title: "供应商规则", content: "新奶源要先验冷链证书。" }),
      call("attachment.read", { name: "销量.csv", text: "口味,周销量\n开心果,120" }, { attachmentId: "a1" }),
      call("web.fetch", { url: "https://www.example.com/post", ok: true, text: "# 冷链标准\n正文" }),
      call("web.fetch", { url: "https://example.com/404", ok: false, text: "Not found" }),
      call("attachment.read", { name: "图.png", images: [] }, { attachmentId: "a2" }),
      call("memory.read", { id: "d3", title: "失败", content: "x" }, {}, "failed"),
    ])!;
    expect(refs.items.map(item => [item.kind, item.title, item.source, item.target])).toEqual([
      ["document", "供应商规则", "知识库", "document:d2"],
      ["attachment", "销量.csv", "销量.csv", "attachment:a1"],
      ["web", "冷链标准", "example.com", "https://www.example.com/post"],
    ]);
  });

  it("counts every distinct piece but keeps eight cards, and folds repeats", () => {
    const documents = Array.from({ length: 10 }, (_, index) => ({ id: `d${index}`, title: `文档 ${index}`, content: "内容" }));
    const refs = taskReferences([call("memory.search", { documents }), call("memory.read", { id: "d0", title: "文档 0", content: "内容" })])!;
    expect(refs.total).toBe(10);
    expect(refs.items).toHaveLength(8);
    expect(taskReferences([call("memory.search", { documents: [] })])).toBeUndefined();
  });

  it("clips long text and reads plain text from markdown", () => {
    const refs = taskReferences([call("memory.read", { id: "d", title: "长文", content: "字".repeat(300) })])!;
    expect(refs.items[0].excerpt).toHaveLength(140);
    expect(refs.items[0].excerpt.endsWith("…")).toBe(true);
    expect(plainText("### 标题\n**粗体** `代码`")).toBe("标题 粗体 代码");
  });

  it("cards new unified memory.search hits and memory.read opens while folding duplicates", () => {
    const refs = taskReferences([
      call("memory.search", {
        hits: [
          { ref: "memory:p1", title: "迁移预演", date: "2026-12-24", source: "nex_bot", conclusion: "发布前先在副本上演练。" },
          { ref: "memory:n1", title: "发版笔记", date: "2026-12-24", source: "笔记", conclusion: "优先使用 release 分支。" },
          { ref: "memory:d1", title: "架构手册", date: "2026-12-24", source: "知识库", conclusion: "Core 只监听回环地址。" },
          { ref: "memory:m1", title: "沟通偏好", date: "2026-12-24", source: "小助手的记忆", conclusion: "回复保持简短。" },
          { ref: "episode:e1", title: "上周复盘", date: "2026-12-23", source: "对话档案", conclusion: "决定拆成两步上线。" },
        ],
        messages: [{ role: "user", content: "之前约定的发布流程是什么？", created_at: 20 }],
        hint: "看正文：memory.read",
      }),
      call("memory.read", { id: "m1", ref: "memory:m1", title: "沟通偏好", content: "回复保持简短，直接给结论。", source: "小助手的记忆", updatedAt: 10 }),
      call("memory.read", { id: "n2", ref: "memory:n2", title: "补充笔记", content: "禁止直推 main。", source: "笔记", updatedAt: 12 }),
      call("memory.read", { id: "e2", ref: "episode:e2", title: "另一段复盘", content: "结论内容", endedAt: 15 }),
    ], 50)!;
    expect(refs.total).toBe(8);
    expect(refs.items.map(item => [item.kind, item.title, item.source, item.target])).toEqual([
      ["document", "迁移预演", "nex_bot", "document:p1"],
      ["memory", "发版笔记", "笔记", undefined],
      ["document", "架构手册", "知识库", "document:d1"],
      ["memory", "沟通偏好", "小助手的记忆", "memory:m1"],
      ["episode", "上周复盘", "对话档案", undefined],
      ["message", "你说过", "聊天记录", undefined],
      ["memory", "补充笔记", "笔记", undefined],
      ["episode", "另一段复盘", "对话档案", undefined],
    ]);
  });
});
