import { describe, expect, it } from "vitest";
import { noteContext, noteOffset } from "./note-anchor";

describe("rendered note anchors", () => {
  it("relocates a unique legacy quote after a translation changes the preceding length", () => {
    const note = { quote: "Widget", start: 3, end: 9 };
    expect(noteOffset("检查 Widget", note)).toBe(3);
    expect(noteOffset("Please check Widget", note)).toBe(13);
    expect(noteOffset("请检查组件", note)).toBeUndefined();
  });

  it("follows the matching context even if another occurrence takes the old offset", () => {
    const original = "旧版 Alpha，当前 Alpha 需更新";
    const start = original.lastIndexOf("Alpha");
    const note = { quote: "Alpha", start, end: start + 5, context: noteContext(original, start, start + 5) };
    const shown = "前".repeat(start) + "Alpha 不变，当前 Alpha 需更新";
    expect(noteOffset(shown, note)).toBe(shown.lastIndexOf("Alpha"));
    expect(noteOffset(original, note)).toBe(start);
  });

  it("does not guess between repeated quotes with missing or tied context", () => {
    const note = { quote: "ABC", start: 0, end: 3 };
    const text = "说明：保留 ABC。保留 ABC。";
    expect(noteOffset(text, note)).toBeUndefined();
    expect(noteOffset(text, { ...note, context: { prefix: "保留 ", suffix: "。" } })).toBeUndefined();
  });

  it("bounds context without splitting a surrogate pair", () => {
    const edge = "a".repeat(31);
    expect(noteContext(`😀${edge}X${edge}😀`, 33, 34)).toEqual({ prefix: edge, suffix: edge });
  });
});
