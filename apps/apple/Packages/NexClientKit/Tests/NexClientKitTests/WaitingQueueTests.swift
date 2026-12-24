import XCTest
@testable import NexClientKit

final class WaitingQueueTests: XCTestCase {
    func testOneLineAndFullDetailAreSeparate() {
        var request = CliRequest(id: "1", key: "a", tool: "Bash", summary: "git …", expiresAt: 200)
        XCTAssertNil(request.fullPermissionDetail)
        request.detail = #"{"command":"git push"}"#
        XCTAssertEqual(WaitingItem(request).line, "要运行 git push")
        XCTAssertEqual(request.fullPermissionDetail, "git push")
        request.detail = #"{"command":"git push","cwd":"/tmp"}"#
        XCTAssertEqual(request.fullPermissionDetail, request.detail)
        request.detail = #"{"command":"git push""#
        XCTAssertNil(request.fullPermissionDetail)
        request.detail = String(repeating: "a", count: 4000)
        XCTAssertNil(request.fullPermissionDetail)
        request.tool = "Edit"
        request.detail = #"{"file_path":"a/b.swift"}"#
        XCTAssertEqual(WaitingItem(request).line, "要修改 b.swift")
        request.tool = "Read"
        XCTAssertEqual(WaitingItem(request).line, "要使用 Read")
        request.kind = .secretFill
        request.summary = "登录\n服务器"
        XCTAssertEqual(WaitingItem(request).line, "要用到密钥：登录 服务器")
    }

    func testMergedQueueAndPinnedItem() {
        var store = CliRequestStore()
        let ask = CliRequest(id: "q", key: "a", kind: .question,
                             questions: [.init(question: "哪天？", options: [.init(label: "今天")])],
                             createdAt: 30, expiresAt: 100)
        store.mergePending([ask, .init(id: "old", key: "a", expiresAt: 49)])
        let attention = CliAttentionSnapshot(sessions: [
            .init(key: "a", phase: .needsYou, rank: 10, counted: true, since: 30),
            .init(key: "b", phase: .error, rank: 0, counted: true, since: 20, error: "失败\n详情"),
            .init(key: "c", phase: .decide, rank: 11, counted: true, since: 40,
                  dispatch: .init(id: "d", botId: "b", title: "", status: .needsUser, question: "算完成吗？"))
        ], needsYou: 3, unread: 0)
        let approval = Approval(row: ["id": "p", "bot_id": "b", "tool_name": "memory.write"])
        let queue = WaitingQueue(requests: store, attention: attention, approvals: [approval], snoozed: [:], now: 50)
        XCTAssertEqual(queue.items.map(\.line), ["要写入长期记忆", "出错了：失败", "哪天？", "算完成吗？"])
        XCTAssertEqual(queue.first(keeping: "request:q")?.line, "哪天？")
        XCTAssertEqual(queue.first(keeping: "gone")?.approval, approval)
        let board = CliBoardWaitingItem(id: "request:q", sessionKey: "a", kind: .request, text: "哪天？",
                                        since: 30, requestId: "q", requestKind: .question, question: "哪天？",
                                        options: ["今天"], singleChoice: true)
        let saved = CliBoardWaitingSnooze.snooze(board, in: [:], now: 50, durationMs: 10)
        let snoozed = WaitingQueue(requests: store, attention: nil, approvals: [], snoozed: saved, now: 55)
        XCTAssertTrue(snoozed.items.isEmpty)
        XCTAssertEqual(snoozed.later.first?.request, ask)
        XCTAssertEqual(WaitingQueue(requests: store, attention: nil, approvals: [], snoozed: saved, now: 60).items.count, 1)
    }

    func testNotificationNeverSubstitutesAnotherRequestOrAnUnrelatedReply() {
        var request = CliRequest(id: "q", key: "a", kind: .question, expiresAt: 10)
        request.mobilePreview = "请选择时间"
        let items = [WaitingItem(request)]
        XCTAssertNil(WaitingNotification(key: "a", botID: nil, requestID: "gone").match(in: items))
        XCTAssertNil(WaitingNotification(key: "b", botID: nil, requestID: "q").match(in: items))
        XCTAssertNil(WaitingNotification(key: "a", botID: nil, preview: "已经完成").match(in: items))
        XCTAssertEqual(WaitingNotification(key: "a", botID: nil, requestID: "q").match(in: items)?.request, request)
        XCTAssertEqual(WaitingNotification(key: "a", botID: nil, preview: "请选择时间").match(in: items)?.request, request)
    }

    func testRejectsReasonOnlyOrMissingChange() {
        var request = CliRequest(id: "p", key: "a", tool: "shell", summary: "git push", detail: "原因：发布", expiresAt: 10)
        XCTAssertNil(request.fullPermissionDetail)
        request.detail = #"{"cwd":"/tmp","reason":"发布"}"#
        XCTAssertNil(request.fullPermissionDetail)
        request.tool = "Edit"
        request.detail = #"{"file_path":"a/b.swift"}"#
        XCTAssertNil(request.fullPermissionDetail)
        request.detail = #"{"file_path":"a/b.swift","old_string":"b","new_string":"c"}"#
        XCTAssertNotNil(request.fullPermissionDetail)
    }
}
