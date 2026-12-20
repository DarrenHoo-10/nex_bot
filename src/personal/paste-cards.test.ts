import { describe, expect, it, vi } from "vitest";
import { MAX_SEND_TEXT, utf8ByteLength } from "../../shared/cli-agents";
import {
  PASTE_CARD_LABEL,
  PASTE_CARD_THRESHOLD,
  combineTextAndPasteCards,
  createPastedTextCard,
  exceedsPasteBodyLimit,
  hasClipboardFiles,
  insertPasteCardIntoText,
  isLongTextPaste,
  pastedTextPreview,
  trimmedBounds,
} from "./paste-cards";

describe("paste-cards Unicode threshold", () => {
  it("treats strictly more than 200 Unicode code points as long across ASCII, CJK, emoji, whitespace, and lone surrogates", () => {
    expect(PASTE_CARD_THRESHOLD).toBe(200);
    expect(isLongTextPaste("")).toBe(false);
    expect(isLongTextPaste("a".repeat(200))).toBe(false);
    expect(isLongTextPaste("a".repeat(201))).toBe(true);
    expect(isLongTextPaste("汉".repeat(200))).toBe(false);
    expect(isLongTextPaste("汉".repeat(201))).toBe(true);
    // 200 non-BMP emoji = 400 UTF-16 code units = 200 Unicode code points.
    expect("😀".repeat(200).length).toBe(400);
    expect(isLongTextPaste("😀".repeat(200))).toBe(false);
    expect(isLongTextPaste("😀".repeat(201))).toBe(true);
    // 199 surrogate pairs + 2 BMP chars = 400 UTF-16 code units = 201 Unicode code points.
    expect(isLongTextPaste("😀".repeat(199) + "ab")).toBe(true);
    // 200 surrogate pairs + 1 BMP char = 401 UTF-16 code units = 201 Unicode code points.
    expect(isLongTextPaste("😀".repeat(200) + "a")).toBe(true);
    // Whitespace and newlines count verbatim without trimming.
    expect(isLongTextPaste(" \n".repeat(100))).toBe(false);
    expect(isLongTextPaste(" \n".repeat(100) + " ")).toBe(true);
    // Lone surrogates each count as one code point, matching Array.from.
    const loneHigh200 = "\ud83d".repeat(200);
    expect(Array.from(loneHigh200).length).toBe(200);
    expect(isLongTextPaste(loneHigh200)).toBe(false);
    expect(isLongTextPaste(loneHigh200 + "\udc00")).toBe(false);
    expect(isLongTextPaste(loneHigh200 + "a")).toBe(true);
    expect(isLongTextPaste("a".repeat(100_000))).toBe(true);
  });

  it("creates minimal cards holding only id and verbatim content", () => {
    const raw = "  first line secret  \n\tsecond line\n\n" + "x".repeat(500) + "\n  ";
    const card = createPastedTextCard(raw);
    expect(card.id).toBeTruthy();
    expect(card.content).toBe(raw);
    expect(Object.keys(card).sort()).toEqual(["content", "id"]);
    expect(PASTE_CARD_LABEL).toBe("粘贴文本");
    expect(pastedTextPreview("----------------------------------------\nsecond line")).toBe("-----------------------------------…");
    expect(pastedTextPreview("\n  second line\nthird line")).toBe("second line");
  });
});

describe("paste-cards combination, insertion, and clipboard guard", () => {
  it("preserves leading/trailing whitespace, indentation, tabs, and blank lines inside cards", () => {
    const first = createPastedTextCard("  \n    const x = 1;\n\n\treturn x;\n  ");
    const second = createPastedTextCard("\r\nline1\r\nline2\r\n");
    expect(combineTextAndPasteCards("  请看这里  ", [first, second])).toBe(
      `请看这里\n\n${first.content}\n\n${second.content}`,
    );
    expect(combineTextAndPasteCards("   ", [first])).toBe(first.content);
    expect(insertPasteCardIntoText("", first.content)).toBe(first.content);
    expect(insertPasteCardIntoText("hello", "world", 5, 5)).toBe("helloworld");
    expect(insertPasteCardIntoText("hello", "world")).toBe("hello\nworld");
    expect(insertPasteCardIntoText("hello\n", "world")).toBe("hello\nworld");
    expect(trimmedBounds("  \thello\n  ")).toEqual({ start: 3, end: 8 });
    expect(trimmedBounds("   ")).toEqual({ start: 3, end: 3 });
  });

  it("detects file payloads in clipboardData without flagging plain text or HTML", () => {
    expect(hasClipboardFiles(null)).toBe(false);
    expect(hasClipboardFiles({})).toBe(false);
    expect(hasClipboardFiles({ files: [], items: [{ kind: "string" }, { kind: "string" }] })).toBe(false);
    expect(hasClipboardFiles({ files: [{}] })).toBe(true);
    expect(hasClipboardFiles({ files: [], items: [{ kind: "file" }] })).toBe(true);
  });
});

describe("paste-cards UTF-8 byte limit", () => {
  it("skips TextEncoder outside UTF-16 bounds, caches cards/fixed segments at the boundary, and matches exact limits", () => {
    const encodeSpy = vi.spyOn(TextEncoder.prototype, "encode");
    try {
      const smallCard = createPastedTextCard("a".repeat(1_000));
      expect(exceedsPasteBodyLimit([], "hello", [smallCard], MAX_SEND_TEXT)).toBe(false);
      expect(encodeSpy).not.toHaveBeenCalled();

      const hugeCard = createPastedTextCard("a".repeat(MAX_SEND_TEXT + 1));
      expect(exceedsPasteBodyLimit([], "", [hugeCard], MAX_SEND_TEXT)).toBe(true);
      expect(encodeSpy).not.toHaveBeenCalled();

      // Boundary band: 12,000 ASCII chars -> min 12,000, max 36,000 > 32,768.
      const boundaryCard = createPastedTextCard("a".repeat(12_000));
      const fixed = ["当前目标：修复"];
      const fixedBytes = utf8ByteLength(fixed[0]);
      encodeSpy.mockClear();

      expect(exceedsPasteBodyLimit(fixed, "hi", [boundaryCard], MAX_SEND_TEXT)).toBe(false);
      expect(encodeSpy).toHaveBeenCalledTimes(2);
      expect(exceedsPasteBodyLimit(fixed, "hi!", [boundaryCard], MAX_SEND_TEXT)).toBe(false);
      expect(encodeSpy).toHaveBeenCalledTimes(2);

      const remainingExact = MAX_SEND_TEXT - fixedBytes - 12_000 - 4; // two "\n\n" separators
      expect(exceedsPasteBodyLimit(fixed, `  ${"b".repeat(remainingExact)}  `, [boundaryCard], MAX_SEND_TEXT)).toBe(
        false,
      );
      encodeSpy.mockClear();
      expect(exceedsPasteBodyLimit(fixed, "b".repeat(remainingExact + 1), [boundaryCard], MAX_SEND_TEXT)).toBe(true);
      expect(encodeSpy).not.toHaveBeenCalled();

      // Exact CJK, emoji, whitespace, and lone surrogate boundaries (32KiB default).
      const cjkCard = createPastedTextCard("汉".repeat(3)); // 9 bytes
      expect(exceedsPasteBodyLimit([], "😀", [cjkCard], 15)).toBe(false); // 9 + 2 + 4
      expect(exceedsPasteBodyLimit([], "😀a", [cjkCard], 15)).toBe(true);
      expect(exceedsPasteBodyLimit([], "   ", [cjkCard], 9)).toBe(false);
      const loneCard = createPastedTextCard("\ud83d"); // U+FFFD -> 3 bytes
      expect(exceedsPasteBodyLimit([], "", [loneCard], 3)).toBe(false);
      expect(exceedsPasteBodyLimit([], "", [loneCard], 2)).toBe(true);
    } finally {
      encodeSpy.mockRestore();
    }
  });
});
