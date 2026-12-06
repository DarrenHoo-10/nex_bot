// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import type { CliItem } from "../../../shared/cli-agents";
import { assistantItem, userItem } from "./fixtures";
import { pageMeta } from "./page-meta";
import { groupItems, replyTails } from "./transcript";
import { htmlPagesByReply } from "./TranscriptView";

const tool = (id: string, ts: number, name: string, input: string, status: "ok" | "error" = "ok"): CliItem => ({ kind: "tool", id, ts, name, input, status, output: "ok" });

describe("page cards", () => {
  it("lists the pages each turn wrote under that turn's final reply, newest first", () => {
    const items: CliItem[] = [
      userItem("u1", 1, "做原型"),
      tool("t1", 2, "Write", "D:\\repo\\docs\\a.html"),
      assistantItem("a1", 3, "先写了一版"),
      tool("t2", 4, "Edit", "D:\\repo\\docs\\b.htm"),
      tool("t3", 5, "Edit", "D:\\repo\\docs\\A.html"),
      tool("t4", 6, "Read", "D:\\repo\\docs\\c.html"),
      tool("t5", 7, "Write", "D:\\repo\\src\\app.ts"),
      tool("t6", 8, "Write", "D:\\repo\\docs\\failed.html", "error"),
      assistantItem("a2", 9, "原型好了"),
      userItem("u2", 10, "解释一下"),
      assistantItem("a3", 11, "好的"),
      userItem("u3", 12, "再改"),
      tool("t7", 13, "apply_patch", "docs/x.html\nsrc/y.ts\ndocs/z.html"),
      assistantItem("a4", 14, "改好了"),
    ];
    const blocks = groupItems(items);
    const pages = htmlPagesByReply(blocks, replyTails(blocks));
    expect([...pages.keys()]).toEqual(["a2", "a4"]);
    expect(pages.get("a2")).toEqual(["D:\\repo\\docs\\A.html", "D:\\repo\\docs\\b.htm"]);
    expect(pages.get("a4")).toEqual(["docs/z.html", "docs/x.html"]);
  });

  it("reads a page's title and description without running it", () => {
    const meta = pageMeta(`<!doctype html><title>  今日待办
      卡片原型 </title><meta name="Description" content="勾选 &amp; 展开"><script>throw new Error("ran")</script>`);
    expect(meta).toEqual({ title: "今日待办 卡片原型", description: "勾选 & 展开" });
    expect(pageMeta("<p>无标题</p>")).toEqual({ title: "", description: "" });
    expect(pageMeta(`<title>${"长".repeat(100)}</title>`).title).toHaveLength(80);
  });
});
