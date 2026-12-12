import XCTest
@testable import NexClientKit

/// Mirrors shared/cli-files.test.ts.
final class CliFilesTests: XCTestCase {
    func testLinesAndColumns() {
        XCTAssertEqual(CliFileRefs.parse("src/a.ts:42"), CliFileRef(path: "src/a.ts", line: 42))
        XCTAssertEqual(CliFileRefs.parse("src/a.ts:42:7"), CliFileRef(path: "src/a.ts", line: 42, column: 7))
        XCTAssertEqual(CliFileRefs.parse("src/a.ts#L12-L20"), CliFileRef(path: "src/a.ts", line: 12, endLine: 20))
        XCTAssertEqual(CliFileRefs.parse("/home/u/a.py:3"), CliFileRef(path: "/home/u/a.py", line: 3))
    }

    func testFileURLsWindowsPathsAndNames() {
        XCTAssertEqual(CliFileRefs.parse("file:///C:/x/a.ts"), CliFileRef(path: "C:/x/a.ts"))
        XCTAssertEqual(CliFileRefs.parse("file:///home/u/a.md"), CliFileRef(path: "/home/u/a.md"))
        XCTAssertEqual(CliFileRefs.parse(#"C:\Users\me\.claude\plans\x.md"#), CliFileRef(path: #"C:\Users\me\.claude\plans\x.md"#))
        XCTAssertEqual(CliFileRefs.parse(#"D:\Program Files\x\a.txt"#), CliFileRef(path: #"D:\Program Files\x\a.txt"#))
        XCTAssertEqual(CliFileRefs.parse("README.md"), CliFileRef(path: "README.md"))
        XCTAssertEqual(CliFileRefs.parse("docs/My%20File.md", loose: true), CliFileRef(path: "docs/My File.md"))
    }

    func testBareNamesUseProjectedFilePathsNotJustHTMLCards() {
        let info = CliTurnInfo(state: .ended, startedAt: 2, hasDetails: true, revision: "done",
                               pages: ["web/index.html"], files: [#"D:\repo\src\Items.ts"#, "https://example.test/notes.md"])
        let raw = CliItem(id: "read", ts: 1, kind: .tool, input: "old/items.ts")
        let rows = [raw, CliItem(id: "prompt", ts: 2, kind: .user, turnId: "turn", turnInfo: info)]
        let bare = CliFileRef(path: "items.ts", line: 7, endLine: 9, column: 3)
        XCTAssertEqual(CliFileRefs.resolvingBareName(bare, in: rows), CliFileRef(path: #"D:\repo\src\Items.ts"#, line: 7, endLine: 9, column: 3))
        XCTAssertEqual(CliFileRefs.resolvingBareName(bare, in: [raw]).path, "old/items.ts")
        XCTAssertEqual(CliFileRefs.resolvingBareName(CliFileRef(path: "index.html"), in: rows).path, "web/index.html")
        for path in ["notes.md", "src/items.ts", "./items.ts", "~/items.ts"] {
            XCTAssertEqual(CliFileRefs.resolvingBareName(CliFileRef(path: path), in: rows).path, path)
        }
    }

    func testLeavesOtherTextAlone() {
        for value in ["https://x.com/a.ts", "mailto:a@b.c", "javascript:alert(1)", "#heading", "docs/", "v1.2.3",
                      "example.com", "C:12", "foo", "file://host/share/a.txt", "git add src/a.ts"] {
            XCTAssertNil(CliFileRefs.parse(value), value)
        }
        XCTAssertNil(CliFileRefs.parse("github.com/x/y.ts", loose: true))
    }

    func testPageMeta() {
        let page = CliPageMeta.parse("""
        <html><head><TITLE lang="zh"> A &amp; B
          page </TITLE><meta content="Say &quot;hi&quot; &#39;x&#39;" name="Description">
        <meta property="og:description" content="OG"></head><body><title>Later</title></body></html>
        """)
        XCTAssertEqual(page, CliPageMeta(title: "A & B page", description: "Say \"hi\" 'x'"))
        XCTAssertEqual(CliPageMeta.parse("<head><meta property='og:description' content='来自 OG'></head>").description, "来自 OG")
        XCTAssertEqual(CliPageMeta.parse("<p>no head</p>"), CliPageMeta(title: "", description: ""))
        let long = CliPageMeta.parse("<title>" + String(repeating: "a", count: 100) + "</title>").title
        XCTAssertEqual(long.count, 80)
        XCTAssertTrue(long.hasSuffix("…"))
    }

    func testPaths() {
        XCTAssertEqual(CliFileRefs.resolve(base: #"D:\repo\docs"#, path: "../src/a.ts"), #"D:\repo\src\a.ts"#)
        XCTAssertEqual(CliFileRefs.resolve(base: "/home/u/repo", path: "./a/b.md"), "/home/u/repo/a/b.md")
        XCTAssertEqual(CliFileRefs.resolve(base: "/x", path: "/abs.ts"), "/abs.ts")
        XCTAssertEqual(CliFileRefs.resolve(base: "/x", path: "~/a.md"), "~/a.md")
        XCTAssertEqual(CliFileRefs.relativeInside(folder: #"D:\Repo"#, path: #"d:\repo\docs\x.html"#), "docs/x.html")
        XCTAssertEqual(CliFileRefs.relativeInside(folder: "/a/b", path: "/a/b/c/d.html"), "c/d.html")
        XCTAssertNil(CliFileRefs.relativeInside(folder: "/a/b", path: "/a/bc/d.html"))
        XCTAssertEqual(CliFileRefs.folder("/a/b/c.md"), "/a/b")
        XCTAssertEqual(CliFileRefs.folder("/c.md"), "/")
    }
}
