import XCTest
@testable import NexClientKit

final class WaitingQueueTests: XCTestCase {
    private func session(_ key: String) -> CliSession {
        CliSession(key: key, deviceId: "device", nativeId: key, cwd: "/", state: .waiting)
    }

    private func queue(_ store: CliRequestStore, _ attention: CliAttentionSnapshot?, _ approvals: [Approval],
                       snoozed: [String: CliBoardWaitingSnooze.Entry], now: Int) -> WaitingQueue {
        let live = WaitingQueue.agentItems(sessions: ["a", "b", "c"].map(session), requests: store,
                                           attention: attention, now: now)
        return WaitingQueue(agents: live, approvals: approvals, snoozed: snoozed, now: now)
    }

    func testOneLineAndFullDetailAreSeparate() {
        var request = CliRequest(id: "1", key: "a", tool: "Bash", summary: "git …", expiresAt: 200)
        XCTAssertTrue(request.permissionContent.incomplete)
        request.detail = #"{"command":"git push"}"#
        XCTAssertEqual(WaitingItem(request).line, "要运行 git push")
        XCTAssertEqual(request.permissionContent.command, "git push")
        request.detail = #"{"command":"git push","cwd":"/tmp"}"#
        XCTAssertEqual(request.permissionContent.directory, "/tmp")
        request.detail = #"{"command":"git push""#
        XCTAssertTrue(request.permissionContent.incomplete)
        request.detail = String(repeating: "a", count: 4000)
        XCTAssertTrue(request.permissionContent.incomplete)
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
        let queue = self.queue(store, attention, [approval], snoozed: [:], now: 50)
        XCTAssertEqual(queue.items.map(\.line), ["要写入长期记忆", "出错了：失败", "哪天？", "算完成吗？"])
        XCTAssertEqual(queue.first(keeping: "request:q")?.line, "哪天？")
        XCTAssertEqual(queue.first(keeping: "gone")?.approval, approval)
        let board = CliBoardWaitingItem(id: "request:q", sessionKey: "a", kind: .request, text: "哪天？",
                                        since: 30, requestId: "q", requestKind: .question, question: "哪天？",
                                        options: ["今天"], singleChoice: true)
        let saved = CliBoardWaitingSnooze.snooze(board, in: [:], now: 50, durationMs: 10)
        let snoozed = self.queue(store, nil, [], snoozed: saved, now: 55)
        XCTAssertTrue(snoozed.items.isEmpty)
        XCTAssertEqual(snoozed.later.first?.request, ask)
        XCTAssertEqual(self.queue(store, nil, [], snoozed: saved, now: 60).items.count, 1)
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
        XCTAssertTrue(request.permissionContent.incomplete)
        request.detail = #"{"cwd":"/tmp","reason":"发布"}"#
        XCTAssertTrue(request.permissionContent.incomplete)
        request.tool = "Edit"
        request.detail = #"{"file_path":"a/b.swift"}"#
        XCTAssertTrue(request.permissionContent.incomplete)
        request.detail = #"{"file_path":"a/b.swift","old_string":"b","new_string":"c"}"#
        XCTAssertFalse(request.permissionContent.incomplete)
    }

    func testCommandFieldsPreserveArgumentsAndExposeGrants() throws {
        var request = CliRequest(id: "p", key: "a", tool: "Bash", expiresAt: 100)
        request.detail = #"{"command":"git push\npwd","description":"推送分支","timeout":30000}"#
        let bash = request.permissionContent
        XCTAssertEqual(bash.command, "git push\npwd")
        XCTAssertEqual(bash.notes, ["推送分支"])
        let extra = try XCTUnwrap(bash.otherArguments)
        XCTAssertEqual(try JSONDecoder().decode([String: Int].self, from: Data(extra.utf8)), ["timeout": 30000])
        request.tool = "shell"
        request.detail = #"{"command":["git","add","a b",""],"cwd":"/Users/amy/work","reason":"暂存文件","additionalPermissions":{"network":{"enabled":true}},"networkApprovalContext":{"host":"example.org","protocol":"https"}}"#
        let shell = request.permissionContent
        XCTAssertEqual(shell.command, "git add 'a b' ''")
        XCTAssertEqual(shell.directory, "~/work")
        XCTAssertEqual(shell.notes, ["暂存文件"])
        XCTAssertEqual(shell.grants, ["额外权限：允许联网", "网络访问：https://example.org"])
        XCTAssertNil(shell.otherArguments)
        XCTAssertNil(shell.raw)
        request.tool = "Read"
        request.detail = #"{"limit":12,"path":"notes.txt"}"#
        XCTAssertEqual(request.permissionContent.fields, ["limit：12", "path：notes.txt"])
    }

    func testPartialCanOnlyBeAllowedOnceInsideConversation() {
        var request = CliRequest(id: "p", key: "a", tool: "Write", expiresAt: 100)
        let prefix = #"{"file_path":"a","content":""#
        for text in [prefix + String(repeating: "a", count: 4000 - prefix.utf16.count), prefix] {
            request.detail = text
            let content = request.permissionContent
            if text == prefix {
                XCTAssertEqual(content.raw, text)
            } else {
                XCTAssertEqual(content.raw, "a\n\n" + String(repeating: "a", count: 4000 - prefix.utf16.count))
                XCTAssertEqual(request.permissionHeading, "要修改 a")
            }
            XCTAssertFalse(content.canAllow(inConversation: false))
            XCTAssertTrue(content.canAllow(inConversation: true))
            XCTAssertFalse(content.canAllow(inConversation: true, always: true))
        }
        request.detail = nil
        XCTAssertFalse(request.permissionContent.canAllow(inConversation: true))
        request.detail = prefix + String(repeating: "a", count: 2200) + #"Z"}"#
        let complete = request.permissionContent
        XCTAssertTrue(complete.canAllow(inConversation: false))
        XCTAssertNil(complete.raw)
        XCTAssertTrue(complete.fields.isEmpty)
        XCTAssertEqual(complete.diffs.first?.added, 1)
        XCTAssertTrue(complete.diffs.first?.lines.contains {
            if case .row(let row) = $0 { return row.pieces.map(\.text).joined().hasSuffix("Z") }
            return false
        } == true)
    }

    func testAdvanceSkipsEveryConversationOnlyItem() throws {
        let current = WaitingItem(CliRequest(id: "p", key: "a", tool: "Bash", expiresAt: 100))
        let question = WaitingItem(CliRequest(id: "q", key: "b", kind: .question, expiresAt: 100))
        let secret = WaitingItem(CliRequest(id: "s", key: "a", kind: .secretReveal, expiresAt: 100))
        let error = try XCTUnwrap(WaitingItem(.init(key: "b", phase: .error, rank: 0, counted: true, since: 20)))
        let decide = try XCTUnwrap(WaitingItem(.init(key: "c", phase: .decide, rank: 0, counted: true, since: 20,
                                                     dispatch: .init(id: "d", botId: "b", title: "", status: .needsUser))))
        let waiting = try XCTUnwrap(WaitingItem(.init(key: "d", phase: .needsYou, rank: 0, counted: true, since: 20),
                                                 waitingSession: session("d")))
        let items = [current, secret, error, decide, waiting]
        XCTAssertNil(WaitingQueue.next(after: current, in: items))
        XCTAssertEqual(WaitingQueue.next(after: current, in: items + [question]), question)
    }

    func testWaitingWithoutCardAndEligibilityOfBothSources() {
        var sessions = ["free", "card", "offline", "hidden", "archived", "wb", "deleted", "idle"].map(session)
        sessions[0].waitingFor = "请输入分支名"
        sessions[2].online = false
        sessions[3].hidden = true
        sessions[4].archived = true
        sessions[7].state = .idle
        let attention = CliAttentionSnapshot(sessions: sessions.map {
            .init(key: $0.key, phase: .needsYou, rank: 0, counted: true, since: 12)
        }, needsYou: sessions.count, unread: 0)
        var store = CliRequestStore()
        store.mergePending(["card", "offline", "hidden", "archived", "wb", "deleted", "gone"].map {
            CliRequest(id: $0, key: $0, createdAt: 20, expiresAt: 90)
        })
        let items = WaitingQueue.agentItems(sessions: sessions,
            workbench: ["wb": .init(id: "w", version: 1, title: "", archived: true)], deleted: ["deleted"],
            requests: store, attention: attention, now: 50)
        let live = WaitingQueue(agents: items, approvals: [], snoozed: [:], now: 50)
        XCTAssertEqual(live.items.map(\.id), ["waiting:free", "request:card"])
        XCTAssertEqual(live.items.first?.line, "请输入分支名")
        let saved = CliBoardWaitingSnooze.snooze(live.items[0].board, in: [:], now: 50)
        let offline = WaitingQueue(agents: live.items, approvals: [], snoozed: saved, now: 51)
        XCTAssertEqual(offline.later.first?.id, "waiting:free")
        XCTAssertEqual(offline.items.first?.id, "request:card")
    }
}
