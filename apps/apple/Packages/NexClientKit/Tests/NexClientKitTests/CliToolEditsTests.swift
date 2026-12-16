import XCTest
@testable import NexClientKit

final class CliToolEditsTests: XCTestCase {
    private func jsonValue(_ object: Any) throws -> JSONValue {
        let data = try JSONSerialization.data(withJSONObject: object)
        return try JSONDecoder().decode(JSONValue.self, from: data)
    }

    func testReadsClaudeEditMultiEditAndWrite() throws {
        let single = CliToolEdits.toolEdits(name: "Edit", value: try jsonValue([
            "file_path": "/a.ts", "old_string": "x", "new_string": "y"
        ]))
        XCTAssertEqual(single, [CliToolEdit(path: "/a.ts", before: "x", after: "y")])

        let multiEdits = (0..<5).map { ["old_string": "o\($0)", "new_string": "n\($0)"] }
        let multi = try XCTUnwrap(CliToolEdits.toolEdits(name: "MultiEdit", value: try jsonValue([
            "file_path": "/b.ts", "edits": multiEdits
        ])))
        XCTAssertEqual(multi.count, CliToolEdits.Limits.files)
        XCTAssertEqual(multi[0], CliToolEdit(path: "/b.ts", before: "o0", after: "n0"))

        let write = CliToolEdits.toolEdits(name: "Write", value: try jsonValue([
            "file_path": "/c.md", "content": "# 新文件"
        ]))
        XCTAssertEqual(write, [CliToolEdit(path: "/c.md", after: "# 新文件")])
    }

    func testReadsPatchRawInsideArgumentsAndPermissionJSON() throws {
        let raw = "*** Begin Patch\n*** Add File: a.md\n+hi"
        XCTAssertEqual(CliToolEdits.toolEdits(name: "apply_patch", input: raw), [CliToolEdit(path: "", patch: raw)])

        let wrapped = CliToolEdits.toolEdits(name: "apply_patch", value: try jsonValue([
            "input": "*** Begin Patch\n*** Update File: a\n@@\n-x\n+y"
        ]))
        XCTAssertTrue(wrapped?.first?.patch?.contains("Update File") == true)

        let jsonStr = #"{"file_path":"/a.ts","old_string":"1","new_string":"2"}"#
        XCTAssertEqual(CliToolEdits.toolEdits(name: "Edit", input: jsonStr), [CliToolEdit(path: "/a.ts", before: "1", after: "2")])

        let permDiffs = try XCTUnwrap(CliToolEdits.permissionDiffs(tool: "Edit", detail: jsonStr))
        XCTAssertEqual(permDiffs.count, 1)
        XCTAssertEqual(permDiffs[0].path, "/a.ts")
        XCTAssertEqual(permDiffs[0].added, 1)
        XCTAssertEqual(permDiffs[0].removed, 1)
    }

    func testIgnoresNonEditingToolsAndIncompleteEdits() throws {
        XCTAssertNil(CliToolEdits.toolEdits(name: "Bash", value: try jsonValue(["command": "rm -rf build"])))
        XCTAssertNil(CliToolEdits.toolEdits(name: "Edit", value: try jsonValue(["file_path": "/a.ts", "old_string": "x"])))
        XCTAssertNil(CliToolEdits.toolEdits(name: "Edit", input: #"{"file_path": "/a.ts", "old_string": "clipped mid-"#))
    }

    func testClipsLongTextAndMarksClipped() throws {
        let long = String(repeating: "a", count: CliToolEdits.Limits.text + 10)
        let edits = try XCTUnwrap(CliToolEdits.toolEdits(name: "Edit", value: try jsonValue([
            "file_path": "/a.ts", "old_string": long, "new_string": "b"
        ])))
        XCTAssertEqual(edits[0].before?.count, CliToolEdits.Limits.text)
        XCTAssertEqual(edits[0].clipped, true)
    }

    func testRechecksEditsOverTheWireAndDecodesOnCliItem() throws {
        let wire: [Any] = [
            ["path": "/a", "before": "x", "after": "y"],
            ["path": "/b"],
            "junk",
            ["patch": "@@ -1 +1 @@"],
        ]
        XCTAssertEqual(CliToolEdits.parseToolEdits(try jsonValue(wire)), [
            CliToolEdit(path: "/a", before: "x", after: "y"),
            CliToolEdit(path: "", patch: "@@ -1 +1 @@"),
        ])
        XCTAssertNil(CliToolEdits.parseToolEdits(.string("nope")))

        let itemJSON: [String: Any] = [
            "id": "t1", "ts": 1000, "kind": "tool", "name": "Edit", "input": "/a.ts", "status": "ok",
            "edits": [["path": "/a.ts", "before": "old", "after": "new", "clipped": true]],
        ]
        let data = try JSONSerialization.data(withJSONObject: itemJSON)
        let decoded = try JSONDecoder().decode(CliItem.self, from: data)
        XCTAssertEqual(decoded.edits, [CliToolEdit(path: "/a.ts", before: "old", after: "new", clipped: true)])

        let diffs = try XCTUnwrap(CliToolEdits.toolDiffs(edits: decoded.edits, output: nil))
        XCTAssertEqual(diffs.files.count, 1)
        XCTAssertTrue(diffs.clipped)
        XCTAssertEqual(diffs.files[0].added, 1)
        XCTAssertEqual(diffs.files[0].removed, 1)

        // Falls back to output when it looks like a patch and edits is absent.
        let fallback = try XCTUnwrap(CliToolEdits.toolDiffs(edits: nil, output: "@@ -1 +1 @@\n-old\n+new"))
        XCTAssertEqual(fallback.files.count, 1)
        XCTAssertFalse(fallback.clipped)
    }
}
