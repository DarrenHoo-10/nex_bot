import { describe, expect, it } from "vitest";
import { diffFile, diffTexts, foldContext, looksLikePatch, parsePatch, wordPieces, type DiffRow } from "./text-diff";

const text = (rows: DiffRow[], side: "before" | "after") =>
  rows.filter(row => row.kind === "ctx" || row.kind === (side === "before" ? "del" : "add"))
    .map(row => row.pieces.map(piece => piece.text).join("")).join("\n");

describe("line diffs", () => {
  it.each([
    ["a\nb\nc", "a\nx\nc"],
    ["", "one\ntwo"],
    ["one\ntwo", ""],
    ["same\nlines\n", "same\nlines\n"],
    ["a\nb\nc\nd\ne\nf", "b\nc\nx\ne\nf\ng"],
    ["const a = 1;\nconst b = 2;\nreturn a + b;", "const a = 1;\nconst c = 3;\nconst b = 2;\nreturn a + b + c;"],
  ])("rebuilds both sides of %j → %j", (before, after) => {
    const rows = diffTexts(before, after);
    expect(text(rows, "before")).toBe(before.replace(/\n$/, ""));
    expect(text(rows, "after")).toBe(after.replace(/\n$/, ""));
  });

  it("numbers old and new lines separately", () => {
    const rows = diffTexts("a\nb\nc", "a\nx\nc");
    expect(rows.map(row => [row.kind, row.old, row.cur])).toEqual(expect.arrayContaining([
      ["ctx", 1, 1], ["del", 2, undefined], ["add", undefined, 2], ["ctx", 3, 3],
    ]));
  });

  it("marks the changed words of a replaced line", () => {
    const [del, add] = diffTexts('freezer.store(base, { temp: "-14C" });', 'freezer.store(base, { temp: "-16C" });').map(row => row.pieces);
    expect(del.filter(piece => piece.change).map(piece => piece.text)).toEqual(["14C"]);
    expect(add.filter(piece => piece.change).map(piece => piece.text)).toEqual(["16C"]);
  });

  it("compares Chinese character by character", () => {
    const marks = wordPieces("评审会定在周五下午", "评审会定在周一上午")!;
    expect(marks[0].filter(piece => piece.change).map(piece => piece.text)).toEqual(["五下"]);
    expect(marks[1].filter(piece => piece.change).map(piece => piece.text)).toEqual(["一上"]);
  });

  it("leaves unrelated lines unmarked", () => {
    expect(wordPieces("import React from 'react';", "完全不同的一行")).toBeUndefined();
  });

  it("folds long unchanged runs but keeps three lines around each change", () => {
    const before = Array.from({ length: 20 }, (_, index) => `line ${index + 1}`).join("\n");
    const lines = foldContext(diffTexts(before, before.replace("line 10", "line ten")));
    expect(lines.map(line => line.kind === "fold" ? `fold:${line.rows.length}` : line.kind)).toEqual([
      "fold:6", "ctx", "ctx", "ctx", "del", "add", "ctx", "ctx", "ctx", "fold:7",
    ]);
    expect(diffFile("a.ts", before, before.replace("line 10", "line ten"))).toMatchObject({ path: "a.ts", added: 1, removed: 1 });
  });
});

describe("patches", () => {
  it("reads a Codex apply_patch", () => {
    const [file] = parsePatch([
      "*** Begin Patch",
      "*** Update File: src/a.ts",
      "@@ function total",
      " const a = 1;",
      "-return a;",
      "+return a + 1;",
      "*** End Patch",
    ].join("\n"));
    expect(file).toMatchObject({ path: "src/a.ts", added: 1, removed: 1 });
    expect(file.lines[0]).toEqual({ kind: "hunk", text: "function total" });
  });

  it("reads a unified diff with several files and line numbers", () => {
    const files = parsePatch([
      "diff --git a/x.ts b/x.ts",
      "index 1..2 100644",
      "--- a/x.ts",
      "+++ b/x.ts",
      "@@ -3,2 +3,2 @@",
      " keep",
      "-old",
      "+new",
      "--- a/y.ts",
      "+++ b/y.ts",
      "@@ -1 +1,2 @@",
      " first",
      "+second",
    ].join("\n"));
    expect(files.map(file => [file.path, file.added, file.removed])).toEqual([["x.ts", 1, 1], ["y.ts", 1, 0]]);
    expect(files[0].lines.filter(line => line.kind !== "hunk")).toMatchObject([
      { kind: "ctx", old: 3, cur: 3 }, { kind: "del", old: 4 }, { kind: "add", cur: 4 },
    ]);
  });

  it("tells patches from other text", () => {
    expect(looksLikePatch("*** Begin Patch\n*** Add File: a.md\n+hi")).toBe(true);
    expect(looksLikePatch("@@ -1 +1 @@\n-a\n+b")).toBe(true);
    expect(looksLikePatch("const x = 1;\n// @@ not a hunk")).toBe(false);
  });
});
