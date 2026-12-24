// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";
import { documentBlocks } from "../../shared/library-content";
import type { LibraryBook } from "../../shared/memory-library";
import { readingCopy } from "./LibraryDocument";
import { caretBox, isZeroRect, wikiLinkMarkup } from "./library-format";

afterEach(() => {
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

function stubRangeRects(
  measure: (text: string, start: number, end: number) => Pick<DOMRect, "left" | "right" | "top" | "bottom" | "width" | "height">,
) {
  const seen: Array<{ selected: string; start: number; end: number }> = [];
  vi.spyOn(document, "createRange").mockImplementation(() => {
    let startNode: Node | null = null;
    let startOffset = 0;
    let endOffset = 0;
    return {
      setStart(node: Node, offset: number) {
        startNode = node;
        startOffset = offset;
      },
      setEnd(_node: Node, offset: number) {
        endOffset = offset;
      },
      getBoundingClientRect() {
        const value = startNode?.nodeValue ?? "";
        const selected = value.slice(startOffset, endOffset);
        seen.push({ selected, start: startOffset, end: endOffset });
        return measure(selected, startOffset, endOffset) as DOMRect;
      },
    } as unknown as Range;
  });
  return seen;
}

describe("library-format caretBox and wikiLinkMarkup", () => {
  it("measures the right edge of the preceding character across nodes when caret sits on a newline", () => {
    const mirror = document.createElement("div");
    const s1 = document.createElement("span");
    s1.textContent = "hello";
    const s2 = document.createElement("span");
    s2.textContent = "[[";
    const s3 = document.createElement("span");
    s3.textContent = "\nworld";
    mirror.append(s1, s2, s3, document.createTextNode("\u200b"));
    document.body.append(mirror);

    const seen = stubRangeRects(selected => {
      if (selected === "\n") return { left: 0, right: 0, top: 0, bottom: 0, width: 0, height: 0 };
      return { left: 40, right: 48, top: 100, bottom: 120, width: 8, height: 20 };
    });

    const rect = caretBox(mirror, 7);
    expect(rect).toEqual({ left: 48, right: 48, top: 100, bottom: 120, width: 0, height: 20 });
    expect(seen).toEqual([{ selected: "[", start: 1, end: 2 }]);
  });

  it("keeps UTF-16 surrogate pairs intact before a newline and on normal offsets", () => {
    const mirror = document.createElement("div");
    mirror.append(document.createTextNode("hi😀\nnext"), document.createTextNode("\u200b"));
    document.body.append(mirror);

    const seen = stubRangeRects(selected => {
      if (selected === "\n") return { left: 0, right: 0, top: 0, bottom: 0, width: 0, height: 0 };
      return { left: 20, right: 36, top: 10, bottom: 30, width: 16, height: 20 };
    });

    const beforeNewline = caretBox(mirror, 4);
    expect(beforeNewline).toEqual({ left: 36, right: 36, top: 10, bottom: 30, width: 0, height: 20 });
    const onEmoji = caretBox(mirror, 2);
    expect(onEmoji).toEqual({ left: 20, right: 36, top: 10, bottom: 30, width: 16, height: 20 });
    expect(seen.map(entry => entry.selected)).toEqual(["😀", "😀"]);
  });

  it("measures empty lines via a temporary zero-width sentinel and restores mirror text", () => {
    const mirror = document.createElement("div");
    const node = document.createTextNode("a\n\nb");
    mirror.append(node, document.createTextNode("\u200b"));
    document.body.append(mirror);

    const seen = stubRangeRects(selected => {
      if (selected === "\u200b") return { left: 12, right: 12, top: 44, bottom: 64, width: 0, height: 20 };
      return { left: 0, right: 0, top: 0, bottom: 0, width: 0, height: 0 };
    });

    const rect = caretBox(mirror, 2);
    expect(rect).toEqual({ left: 12, right: 12, top: 44, bottom: 64, width: 0, height: 20 });
    expect(seen).toEqual([{ selected: "\u200b", start: 2, end: 3 }]);
    expect(node.nodeValue).toBe("a\n\nb");
    expect(isZeroRect({ left: 0, top: 0, width: 0, height: 0 })).toBe(true);
    expect(isZeroRect(rect)).toBe(false);
  });

  it("omits pageSlug only when titleSlug matches cleanly and sanitizes brackets/pipes in labels", () => {
    expect(wikiLinkMarkup({ title: "发布规范", pageSlug: "发布规范" })).toBe("[[发布规范]]");
    expect(wikiLinkMarkup({ title: "设计令牌", pageSlug: "tokens" })).toBe("[[tokens|设计令牌]]");
    expect(wikiLinkMarkup({ title: "A|B", pageSlug: "a-b" })).toBe("[[a-b|A B]]");
    expect(wikiLinkMarkup({ title: "API [v2] | Draft", pageSlug: "api-v2-draft" })).toBe("[[api-v2-draft|API v2 Draft]]");
    expect(wikiLinkMarkup({ title: "[]|", pageSlug: "page-1" })).toBe("[[page-1]]");
  });
});

describe("LibraryDocument readingCopy table block alignment", () => {
  it("skips wire-split residual table paragraphs so following paragraph block IDs stay aligned", () => {
    const raw = [
      "| 名称 | 链接 |",
      "| --- | --- |",
      "| A | [[tokens|设计令牌]] |",
      "| B | 普通文本 |",
      "",
      "表格后的第一段。",
      "",
      "表格后的第二段。",
    ].join("\n");
    const wire = documentBlocks(raw, ["s1"], false);
    expect(wire.map(b => b.kind)).toEqual(["table", "paragraph", "paragraph", "paragraph"]);
    const ids = ["id-table", "id-broken-rows", "id-p1", "id-p2"];
    const baseBook = (changedBlockIds: string[]): LibraryBook => ({
      id: "book-1",
      title: "规范",
      cover: "nex",
      scope: "workspace",
      revision: "rev-1",
      updatedAt: 1,
      memoryCount: 0,
      documentCount: 1,
      sourceIds: ["s1"],
      related: [],
      wikiBook: true,
      editable: true,
      chapters: [{
        id: "ch-1",
        title: "页面",
        revision: "ch-rev-1",
        updatedAt: 1,
        contributors: [],
        saved: false,
        unread: true,
        rawContent: raw,
        changedBlockIds,
        blocks: wire.map((block, i) => ({ ...block, id: ids[i] })),
      }],
    });

    const aligned = readingCopy(baseBook(["id-p1"]));
    const blocks = aligned.chapters[0].blocks;
    expect(blocks.map(b => ({ kind: b.kind, id: b.id }))).toEqual([
      { kind: "table", id: "id-table" },
      { kind: "paragraph", id: "id-p1" },
      { kind: "paragraph", id: "id-p2" },
    ]);
    expect(blocks[0].rows).toHaveLength(3);
    expect(aligned.chapters[0].changedBlockIds).toEqual(["id-p1"]);

    const tableRowChanged = readingCopy(baseBook(["id-broken-rows"]));
    expect(tableRowChanged.chapters[0].changedBlockIds).toEqual(["id-table"]);
  });
});
