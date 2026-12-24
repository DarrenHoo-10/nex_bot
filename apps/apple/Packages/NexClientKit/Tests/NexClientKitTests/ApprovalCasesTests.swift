import Foundation
import XCTest
@testable import NexClientKit

struct ApprovalExample: Decodable {
    let id: String
    let engine: String
    let tool: String
    let summary: String
    let detail: String?
    let result: String
    let command: String?
    let shows: [String]

    // Include text accessible by expansion (other arguments, directory and folds).
    func missing(in content: PermissionContent) -> [String] {
        var visible = [content.command, content.raw, content.directory, content.originalDirectory,
                       content.otherArguments].compactMap { $0 }
        visible += content.notes + content.grants + content.fields + content.operations
        for file in content.diffs {
            visible.append(file.path)
            for line in file.lines {
                switch line {
                case .row(let row): visible.append(row.pieces.map(\.text).joined())
                case .fold(let rows): visible += rows.map { $0.pieces.map(\.text).joined() }
                case .hunk(let text): visible.append(text)
                }
            }
        }
        return shows.filter { fragment in !visible.contains { $0.contains(fragment) } }
    }

    func accepts(_ content: PermissionContent) -> Bool {
        result == content.result.rawValue || (result == "full_or_partial" && content.result != .none)
    }
}

final class ApprovalCasesTests: XCTestCase {
    func testNestedSlimBoundaries() throws {
        var request = CliRequest(id: "p", key: "d:claude:s", tool: "Bash", expiresAt: 1)
        for size in [49, 50] {
            let array = Array(repeating: 1, count: size)
            let object = Dictionary(uniqueKeysWithValues: array.indices.map { (String($0), 1) })
            for value in [array as Any, object as Any] {
                let data = try JSONSerialization.data(withJSONObject: ["command": "pwd", "meta": ["inner": value]])
                request.detail = String(decoding: data, as: UTF8.self)
                XCTAssertEqual(request.permissionContent.result, size == 50 ? .partial : .full)
            }
        }
        request.detail = #"{"command":"pwd","meta":{"value":""# + String(repeating: "x", count: 1999) + #""}}"#
        XCTAssertEqual(request.permissionContent.result, .partial)
    }

    func testPartialCommandOnlyFromTopLevel() {
        var request = CliRequest(id: "p", key: "d:codex:s", tool: "shell", summary: "ignored", expiresAt: 1)
        request.detail = #"{"meta":{"cmd":"echo"#
        XCTAssertEqual(request.permissionContent.result, .none)
        request.detail = #"{"cmd":"   "#
        XCTAssertEqual(request.permissionContent.command, "   ")
        XCTAssertEqual(request.permissionContent.result, .partial)
        request.detail = #"{"command":["git","add","a b"#
        XCTAssertEqual(request.permissionContent.command, "git add 'a b'")
        XCTAssertEqual(request.permissionContent.result, .partial)
    }

    func testInvalidHunkPreservesRawAndCRLFIsVisible() {
        var request = CliRequest(id: "p", key: "d:codex:s", tool: "apply_patch", expiresAt: 1)
        request.detail = "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n-x\n+y\n"
        XCTAssertEqual(request.permissionContent.result, .partial)
        XCTAssertEqual(request.permissionContent.raw, request.detail)
        request.tool = "Edit"
        request.detail = #"{"file_path":"a","old_string":"a\r\nb","new_string":"a\nb"}"#
        XCTAssertTrue(request.permissionContent.fields.contains("a：只改了换行格式"))
    }

    func testSharedApprovals() throws {
        let url = try XCTUnwrap(Bundle.module.url(forResource: "approval-cases", withExtension: "json"))
        let examples = try JSONDecoder().decode([ApprovalExample].self, from: Data(contentsOf: url))
        XCTAssertEqual(examples.count, 28)
        for example in examples {
            let request = CliRequest(id: example.id, key: "computer:\(example.engine):session",
                                     tool: example.tool, summary: example.summary, detail: example.detail, expiresAt: 100)
            let content = request.permissionContent
            XCTAssertTrue(example.accepts(content), "\(example.id) got \(content.result)")
            if let command = example.command { XCTAssertEqual(content.command, command, example.id) }
            XCTAssertEqual(example.missing(in: content), [], example.id)
            XCTAssertEqual(content.canAllow(inConversation: false), content.result == .full, example.id)
            XCTAssertEqual(content.canAllow(inConversation: true), content.result != .none, example.id)
            XCTAssertFalse(content.canAllow(inConversation: false, always: true), example.id)
            XCTAssertEqual(content.canAllow(inConversation: true, always: true), content.result == .full, example.id)
        }
    }
}
