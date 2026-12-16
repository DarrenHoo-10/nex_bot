import XCTest
@testable import NexClientKit

final class TextDiffTests: XCTestCase {
    private func sideText(_ rows: [DiffRow], side: String) -> String {
        let wanted: DiffKind = side == "before" ? .del : .add
        return rows
            .filter { $0.kind == .ctx || $0.kind == wanted }
            .map { $0.pieces.map(\.text).joined() }
            .joined(separator: "\n")
    }

    func testRebuildsBothSides() {
        let cases: [(String, String)] = [
            ("a\nb\nc", "a\nx\nc"),
            ("", "one\ntwo"),
            ("one\ntwo", ""),
            ("same\nlines\n", "same\nlines\n"),
            ("a\nb\nc\nd\ne\nf", "b\nc\nx\ne\nf\ng"),
            ("const a = 1;\nconst b = 2;\nreturn a + b;", "const a = 1;\nconst c = 3;\nconst b = 2;\nreturn a + b + c;"),
        ]
        for (before, after) in cases {
            let rows = TextDiff.diffTexts(before, after)
            let expectedBefore = before.hasSuffix("\n") ? String(before.dropLast()) : before
            let expectedAfter = after.hasSuffix("\n") ? String(after.dropLast()) : after
            XCTAssertEqual(sideText(rows, side: "before"), expectedBefore)
            XCTAssertEqual(sideText(rows, side: "after"), expectedAfter)
        }
    }

    func testNumbersOldAndNewLinesSeparately() {
        let rows = TextDiff.diffTexts("a\nb\nc", "a\nx\nc")
        XCTAssertEqual(rows.count, 4)
        XCTAssertEqual(rows[0].kind, .ctx); XCTAssertEqual(rows[0].old, 1); XCTAssertEqual(rows[0].cur, 1)
        XCTAssertEqual(rows[1].kind, .del); XCTAssertEqual(rows[1].old, 2); XCTAssertNil(rows[1].cur)
        XCTAssertEqual(rows[2].kind, .add); XCTAssertNil(rows[2].old); XCTAssertEqual(rows[2].cur, 2)
        XCTAssertEqual(rows[3].kind, .ctx); XCTAssertEqual(rows[3].old, 3); XCTAssertEqual(rows[3].cur, 3)
    }

    func testMarksChangedWordsOfReplacedLine() {
        let rows = TextDiff.diffTexts(#"freezer.store(base, { temp: "-14C" });"#, #"freezer.store(base, { temp: "-16C" });"#)
        XCTAssertEqual(rows.count, 2)
        let delChanged = rows[0].pieces.filter { $0.change != nil }.map(\.text)
        let addChanged = rows[1].pieces.filter { $0.change != nil }.map(\.text)
        XCTAssertEqual(delChanged, ["14C"])
        XCTAssertEqual(addChanged, ["16C"])
    }

    func testComparesChineseCharacterByCharacter() throws {
        let marks = try XCTUnwrap(TextDiff.wordPieces("评审会定在周五下午", "评审会定在周一上午"))
        XCTAssertEqual(marks.0.filter { $0.change != nil }.map(\.text), ["五下"])
        XCTAssertEqual(marks.1.filter { $0.change != nil }.map(\.text), ["一上"])
    }

    func testLeavesUnrelatedLinesUnmarked() {
        XCTAssertNil(TextDiff.wordPieces("import React from 'react';", "完全不同的一行"))
    }

    func testFoldsLongUnchangedRunsKeepingThreeContextLines() {
        let before = (1...20).map { "line \($0)" }.joined(separator: "\n")
        let after = before.replacingOccurrences(of: "line 10", with: "line ten")
        let lines = TextDiff.foldContext(TextDiff.diffTexts(before, after))
        let kinds = lines.map { line -> String in
            switch line {
            case .fold(let rows): "fold:\(rows.count)"
            case .row(let row): row.kind.rawValue
            case .hunk: "hunk"
            }
        }
        XCTAssertEqual(kinds, ["fold:6", "ctx", "ctx", "ctx", "del", "add", "ctx", "ctx", "ctx", "fold:7"])
        let file = TextDiff.diffFile(path: "a.ts", before: before, after: after)
        XCTAssertEqual(file.path, "a.ts")
        XCTAssertEqual(file.added, 1)
        XCTAssertEqual(file.removed, 1)
    }

    func testReadsCodexApplyPatch() throws {
        let patch = [
            "*** Begin Patch",
            "*** Update File: src/a.ts",
            "@@ function total",
            " const a = 1;",
            "-return a;",
            "+return a + 1;",
            "*** End Patch",
        ].joined(separator: "\n")
        let files = TextDiff.parsePatch(patch)
        let file = try XCTUnwrap(files.first)
        XCTAssertEqual(file.path, "src/a.ts")
        XCTAssertEqual(file.added, 1)
        XCTAssertEqual(file.removed, 1)
        XCTAssertEqual(file.lines.first, .hunk("function total"))
    }

    func testReadsUnifiedDiffWithMultipleFilesAndLineNumbers() throws {
        let patch = [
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
        ].joined(separator: "\n")
        let files = TextDiff.parsePatch(patch)
        XCTAssertEqual(files.count, 2)
        XCTAssertEqual(files[0].path, "x.ts"); XCTAssertEqual(files[0].added, 1); XCTAssertEqual(files[0].removed, 1)
        XCTAssertEqual(files[1].path, "y.ts"); XCTAssertEqual(files[1].added, 1); XCTAssertEqual(files[1].removed, 0)
        let rows = files[0].lines.compactMap { line -> DiffRow? in
            if case .row(let row) = line { return row }
            return nil
        }
        XCTAssertEqual(rows.count, 3)
        XCTAssertEqual(rows[0].kind, .ctx); XCTAssertEqual(rows[0].old, 3); XCTAssertEqual(rows[0].cur, 3)
        XCTAssertEqual(rows[1].kind, .del); XCTAssertEqual(rows[1].old, 4)
        XCTAssertEqual(rows[2].kind, .add); XCTAssertEqual(rows[2].cur, 4)
    }

    func testTellsPatchesFromOtherText() {
        XCTAssertTrue(TextDiff.looksLikePatch("*** Begin Patch\n*** Add File: a.md\n+hi"))
        XCTAssertTrue(TextDiff.looksLikePatch("@@ -1 +1 @@\n-a\n+b"))
        XCTAssertFalse(TextDiff.looksLikePatch("const x = 1;\n// @@ not a hunk"))
    }

    func testCodeSyntaxLabelsAndTokenizing() {
        XCTAssertEqual(CodeSyntax.languageLabel(""), "代码")
        XCTAssertEqual(CodeSyntax.languageLabel("ts"), "TypeScript")
        XCTAssertEqual(CodeSyntax.languageLabel("swift"), "Swift")
        XCTAssertEqual(CodeSyntax.extensionLanguage(of: "src/app/Main.tsx"), "tsx")

        let tokens = CodeSyntax.tokenize(#"const n = count("hi") // note"#, language: "ts")
        XCTAssertTrue(tokens.contains(CodeToken(text: "const", kind: .keyword)))
        XCTAssertTrue(tokens.contains(CodeToken(text: "count", kind: .call)))
        XCTAssertTrue(tokens.contains(CodeToken(text: #""hi""#, kind: .string)))
        XCTAssertTrue(tokens.contains(CodeToken(text: "// note", kind: .comment)))

        let pyTokens = CodeSyntax.tokenize("x = 42 # py comment", language: "py")
        XCTAssertTrue(pyTokens.contains(CodeToken(text: "42", kind: .number)))
        XCTAssertTrue(pyTokens.contains(CodeToken(text: "# py comment", kind: .comment)))
    }
}
