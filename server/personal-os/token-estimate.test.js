import { expect, it } from "vitest";
import { IMAGE_TOKENS, tokens } from "./token-estimate.ts";
it("counts each image as a fixed cost instead of its base64 length", () => {
    const data = "A".repeat(1_500_000);
    const text = tokens([{ type: "text", text: "能看到图片吗" }]);
    for (const part of [
        { type: "image", data, mimeType: "image/jpeg" },
        { type: "image", source: { type: "base64", media_type: "image/jpeg", data } },
        { type: "image_url", image_url: { url: `data:image/jpeg;base64,${data}` } },
    ]) {
        const estimate = tokens({ messages: [{ role: "user", content: [{ type: "text", text: "能看到图片吗" }, part] }] });
        expect(estimate).toBeGreaterThan(text + IMAGE_TOKENS);
        expect(estimate).toBeLessThan(text + IMAGE_TOKENS + 100);
    }
    expect(tokens("A".repeat(3000))).toBe(1000);
    expect(tokens("合成")).toBe(3);
});
it("ignores opaque replay data in both Pi and wire blocks but counts actual reasoning and ordinary fields", () => {
    const signature = "S".repeat(300_000);
    const text = { type: "thinking", thinking: "保留这段文字".repeat(200) };
    const blocks = [
        { ...text, thinkingSignature: signature },
        { ...text, signature },
        { ...text, redacted: true, thinkingSignature: signature },
        { type: "redacted_thinking", data: signature },
    ];
    const payload = { messages: [{ role: "assistant", content: blocks }] };
    const original = JSON.stringify(payload);
    expect(tokens(payload)).toBe(tokens({ messages: [{ role: "assistant", content: [text, text, { ...text, redacted: true }, { type: "redacted_thinking" }] }] }));
    expect(tokens(payload)).toBeGreaterThan(tokens(text.thinking) * 3);
    expect(JSON.stringify(payload)).toBe(original);
    expect(tokens({ type: "toolCall", arguments: { signature, thinkingSignature: signature, data: signature } })).toBeGreaterThan(300_000);
    expect(tokens(JSON.stringify(blocks[0]))).toBeGreaterThan(100_000);
});
