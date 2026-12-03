import { describe, expect, it } from "vitest";
import {
  buildMatchSnippet,
  findHighlightSpans,
  formatFindCount,
  isSessionFindShortcut,
  matchFuzzyTerm,
  searchTranscriptEntries,
  splitSearchTerms,
} from "./transcript-search";

describe("transcript fuzzy search", () => {
  it("splits whitespace-separated unique lower-cased terms", () => {
    expect(splitSearchTerms("  Quota   Cache quota  ")).toEqual(["quota", "cache"]);
    expect(splitSearchTerms("   ")).toEqual([]);
  });

  it("matches exact substrings, separator-insensitive tokens, and tight fuzzy subsequences", () => {
    expect(matchFuzzyTerm("Hello Quota Cache", "quota")).toEqual({ start: 6, end: 11, tier: 0 });
    expect(matchFuzzyTerm("Claude Code session", "claudecode")).toEqual({ start: 0, end: 11, tier: 1 });
    expect(matchFuzzyTerm("Read quota_cache.json", "quotacache")).toEqual({ start: 5, end: 16, tier: 1 });
    expect(matchFuzzyTerm("配额数据手动刷新完成", "配额刷新")).toEqual({ start: 0, end: 8, tier: 2 });
    expect(matchFuzzyTerm("StreamObserver proxy", "strob")).toEqual({ start: 0, end: 8, tier: 2 });
  });

  it("rejects noisy scattered matches across distant text or paragraphs", () => {
    const distant = "alpha " + "x".repeat(40) + " beta " + "y".repeat(40) + " gamma";
    expect(matchFuzzyTerm(distant, "abg")).toBeNull();
    expect(matchFuzzyTerm("配额\n\n刷新", "配额刷新")).toBeNull();
    expect(matchFuzzyTerm("配额\n \n刷新。配额_刷新", "配额刷新")).toEqual({ start: 8, end: 13, tier: 1 });
  });

  it("matches multi-term queries across primary and translated text in chronological order", () => {
    const entries = [
      { id: "m1", text: "First message about Claude Code" },
      { id: "m2", text: "Fixed StreamObserver proxy", altText: "修复了流式代理与配额缓存" },
      { id: "m3", text: "unrelated message" },
      { id: "m4", progressId: "p1", activityId: "a1", text: "read_file quota_cache.json" },
    ];
    expect(searchTranscriptEntries(entries, "claudecode").map((m) => m.id)).toEqual(["m1"]);
    expect(searchTranscriptEntries(entries, "配额缓存")).toEqual([
      expect.objectContaining({ id: "m2", fromAlt: true, tier: 0 }),
    ]);
    expect(searchTranscriptEntries(entries, "strob 配额").map((m) => m.id)).toEqual(["m2"]);
    expect(searchTranscriptEntries(entries, "quotacache")).toEqual([
      expect.objectContaining({ id: "m4", progressId: "p1", activityId: "a1", tier: 1 }),
    ]);
  });

  it("finds merged non-overlapping highlight spans for exact and fuzzy terms", () => {
    expect(findHighlightSpans("quota and QUOTA cache", "quota cache")).toEqual([
      { start: 0, end: 5 },
      { start: 10, end: 15 },
      { start: 16, end: 21 },
    ]);
    expect(findHighlightSpans("配额数据手动刷新完成", "配额刷新")).toEqual([{ start: 0, end: 8 }]);
  });

  it("builds bounded single-line snippets around matches", () => {
    const long = "前文".repeat(30) + "关键配额快照" + "后文".repeat(30);
    const snippet = buildMatchSnippet(long, 60, 66, 40);
    expect(snippet).toContain("关键配额快照");
    expect(snippet.startsWith("…")).toBe(true);
    expect(snippet.endsWith("…")).toBe(true);
    expect(snippet.length).toBeLessThanOrEqual(40);
  });

  it("recognizes Ctrl+F on Windows/Linux and Command+F on macOS", () => {
    const base = { key: "f", ctrlKey: false, metaKey: false, altKey: false, shiftKey: false };
    expect(isSessionFindShortcut({ ...base, ctrlKey: true }, false)).toBe(true);
    expect(isSessionFindShortcut({ ...base, metaKey: true }, false)).toBe(false);
    expect(isSessionFindShortcut({ ...base, metaKey: true }, true)).toBe(true);
    expect(isSessionFindShortcut({ ...base, ctrlKey: true }, true)).toBe(false);
    expect(isSessionFindShortcut({ ...base, ctrlKey: true, shiftKey: true }, false)).toBe(false);
    expect(isSessionFindShortcut({ ...base, key: "F", metaKey: true }, true)).toBe(true);
  });

  it("formats counter labels cleanly", () => {
    expect(formatFindCount("", 0, 0)).toBe("");
    expect(formatFindCount("abc", 0, 0)).toBe("无结果");
    expect(formatFindCount("abc", 2, 5)).toBe("3/5");
  });
});
