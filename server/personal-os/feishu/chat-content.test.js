import { describe, expect, it } from "vitest";
import { chatFormat, chatPayload, markdownParts, postFits } from "./chat-content.ts";
describe("Feishu chat formats", () => {
    it.each(["收到！", "第一行\n第二行", "v1.2.3 #37", "a_b_c = 2 * 3", "显示 \\*\\* 原文", "价格 5 ~ 10"])("keeps ordinary text as text: %s", (source) => {
        expect(chatFormat(source)).toBe("text");
        expect(chatPayload(source, "text")).toEqual({ msgType: "text", content: JSON.stringify({ text: source }) });
    });
    it.each([
        "**重点**", "*强调*", "看 `config.ts`", "## 进度", "> 引用", "1. 第一步\n2. 第二步",
        "- [x] 完成", "~~旧版本~~", "[文档](https://example.com)", "~~~ts\nlet ok = true\n~~~",
        "| 标题 | 状态 |\n| --- | --- |\n| A | 完成 |",
    ])("detects Markdown: %s", (source) => {
        expect(chatFormat(source)).toBe("post");
    });
    it("honors explicit formats", () => {
        expect(chatFormat("**原样**", "text")).toBe("text");
        expect(chatFormat("收到", "post")).toBe("post");
        expect(chatFormat("**报告**", "card")).toBe("card");
    });
    it("preserves a whole code block across the old 3500-character boundary", () => {
        const source = "```ts\n" + "  console.log(42);\n".repeat(300) + "```";
        expect(markdownParts(source)).toEqual([source]);
    });
    it("bounds large rich posts by encoded bytes, reopening split code fences without splitting emoji", () => {
        const code = "界".repeat(3793) + "😀" + "行".repeat(10_000);
        const source = "```ts\n" + code + "\n```";
        const parts = markdownParts(source);
        expect(parts.length).toBeGreaterThan(1);
        for (const part of parts) {
            expect(postFits(chatPayload(part, "post").content)).toBe(true);
            expect(part).toMatch(/^```(?:ts)?\n[\s\S]*\n```$/);
            expect(part).not.toMatch(/[\uD800-\uDFFF]/u);
        }
        expect(parts.join("").replaceAll("\n``````\n", "")).toBe(source);
    });
});
