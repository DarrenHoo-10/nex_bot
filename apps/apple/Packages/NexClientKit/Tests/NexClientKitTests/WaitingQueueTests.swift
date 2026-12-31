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

    func testSessionMessageReviewIsLiteralAndSingleUse() {
        let summary = "向「乙」发送一条消息"
        var request = CliRequest(id: "m", key: "d:codex:s", tool: "nexbot:message:confirm",
                                 summary: summary, always: true, expiresAt: 200)
        let prefix = "发送方  甲\n通信 ID  w1\n接收方  乙\n通信 ID  w2\n\n"
        let full = prefix + String(repeating: "字", count: 4000 - prefix.utf16.count - 3) + "🌍\n"
        XCTAssertEqual(full.utf16.count, 4000)
        for body in [full, #"{"command":"pwd","changes":{"a":{"type":"delete"}}}"#,
                     "*** Begin Patch\n*** Delete File: a\n*** End Patch", "  **原文**\n[链接](https://example.org)\n  "] {
            request.detail = body
            let content = request.permissionContent
            XCTAssertEqual(content.raw, body)
            XCTAssertEqual(request.permissionDetail, body)
            XCTAssertEqual(request.inlineDetail, body)
            XCTAssertNil(content.command)
            XCTAssertTrue(content.diffs.isEmpty && content.fields.isEmpty && content.fileOperations.isEmpty)
            XCTAssertEqual(content.result, .full)
            XCTAssertTrue(content.canAllow(inConversation: false))
            XCTAssertFalse(content.canAllow(inConversation: true, always: true))
        }
        XCTAssertEqual(request.permissionHeading, "发送会话消息")
        XCTAssertEqual(WaitingItem(request).line, "发送会话消息 · \(summary)")
        XCTAssertEqual(WaitingItem(request).board.kindLabel, "发送会话消息")
        XCTAssertEqual(CliNotify.requestBody(request), "发送会话消息 · \(summary)")
        XCTAssertFalse(request.offersAlways)
        XCTAssertNil(request.inlineChoices)
        var store = CliRequestStore()
        store.mergePending([request])
        XCTAssertEqual(store.nextExpiry(now: 199), 200)
        XCTAssertTrue(store.pending(request.key, now: 200).isEmpty)
        let invalidBodies: [String?] = [nil, "  \n", full + "x"]
        for invalid in invalidBodies {
            request.detail = invalid
            XCTAssertFalse(request.permissionContent.canAllow(inConversation: true))
        }
        request.detail = full
        request.summary = ""
        XCTAssertFalse(request.permissionContent.canAllow(inConversation: true))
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
            XCTAssertEqual(content.canAllow(inConversation: true), text != prefix)
            XCTAssertFalse(content.canAllow(inConversation: true, always: true))
        }
        request.detail = nil
        XCTAssertFalse(request.permissionContent.canAllow(inConversation: true))
        request.detail = prefix + String(repeating: "a", count: 1997) + #"Z"}"#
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

    func testScreenPromptsKeepCommandAndPathSeparateFromExplanation() {
        var request = CliRequest(id: "s", key: "a", tool: "Read",
            summary: #"C:\Users\Administrator\AppData\Local\Temp\permprobe\outside\x.txt"#,
            detail: "Read file", expiresAt: 100)
        XCTAssertEqual(request.permissionContent.raw, request.summary)
        XCTAssertTrue(request.permissionContent.canAllow(inConversation: false))
        request.key = "device:codex:session"
        request.tool = "shell"
        request.summary = "git init probe2"
        request.detail = "Would you like to run the following command?\nReason: create the repository"
        XCTAssertEqual(request.permissionContent.command, "git init probe2")
        XCTAssertEqual(request.permissionContent.notes, [request.detail!])
        XCTAssertTrue(request.permissionContent.canAllow(inConversation: false))
        request.key = "device:claude:session"
        request.tool = "Bash command"
        request.summary = "Initialize a new git repository named probe-repo"
        request.detail = "git init probe-repo\nThis command requires approval"
        XCTAssertEqual(request.permissionContent.command, request.detail)
        XCTAssertTrue(request.permissionContent.notes.contains(request.summary))
        request.tool = "Bash"
        request.summary = "pwd"
        request.detail = nil
        XCTAssertEqual(request.permissionContent.command, "pwd")
        request.tool = "shell"
        request.detail = "Reason: pwd"
        XCTAssertFalse(request.permissionContent.canAllow(inConversation: true))
        request.detail = #"{"cwd":"/tmp","reason":"pwd"}"#
        XCTAssertFalse(request.permissionContent.canAllow(inConversation: true))
        request.tool = "custom"
        request.summary = "发布文档"
        request.detail = #"{"file":"guide.md"}"#
        XCTAssertTrue(request.permissionContent.notes.contains(request.summary))
        request.detail = nil
        XCTAssertFalse(request.permissionContent.canAllow(inConversation: true))
    }

    func testPatchAccountsForEveryOperationAndFallsBackToSource() {
        var request = CliRequest(id: "p", key: "a", tool: "apply_patch", expiresAt: 100)
        request.detail = """
        *** Begin Patch
        *** Update File: A
        @@
        -old
        +new
        *** Delete File: B
        *** Update File: D
        *** Move to: C
        *** End Patch
        """
        let patch = request.permissionContent
        XCTAssertEqual(patch.operations, ["删除 B", "移动 D → C"])
        XCTAssertEqual(patch.diffs.map(\.path), ["A"])
        XCTAssertFalse(patch.incomplete)
        XCTAssertEqual(request.permissionHeading, "要改动 3 个文件")
        XCTAssertEqual(WaitingItem(request).line, "要改动 3 个文件，删除 1 个")
        XCTAssertEqual(patch.fileOperations.map(\.isDeletion), [true, false])
        XCTAssertEqual(TextDiff.parsePatch(request.detail!).map(\.path), ["A"])
        request.detail = "diff --git a/A b/C\nsimilarity index 100%\nrename from A\nrename to C"
        XCTAssertEqual(request.permissionContent.operations, ["移动 A → C"])
        request.detail = "*** Begin Patch\n*** Delete File: B\n*** Update File: A\n@@\n*** End Patch"
        XCTAssertTrue(request.permissionContent.incomplete)
        XCTAssertEqual(request.permissionContent.raw, request.detail)
        request.detail = #"{"changes":{"B":{"type":"delete"},"D":{"type":"update","move_path":"C"}}}"#
        XCTAssertEqual(request.permissionContent.operations, ["删除 B", "移动 D → C"])
        XCTAssertEqual(WaitingItem(request).line, "要改动 2 个文件，删除 1 个")
        request.detail = "*** Begin Patch\n*** Update File: A\n*** Move to: B\n@@\n-x\n+y\n*** Add File: C\n+new\n*** End Patch"
        XCTAssertEqual(request.permissionHeading, "要改动 2 个文件")
        XCTAssertEqual(WaitingItem(request).line, "要改动 2 个文件")
        request.tool = "MultiEdit"
        request.detail = #"{"file_path":"A","edits":[{"old_string":"x","new_string":"y"},{"oops":true}]}"#
        XCTAssertTrue(request.permissionContent.incomplete)
        XCTAssertEqual(request.permissionContent.raw, request.detail)
        request.tool = "Edit"
        request.detail = #"{"file_path":"A","old_string":"x","new_string":"y","replace_all":true}"#
        XCTAssertTrue(request.permissionContent.otherArguments?.contains("replace_all") == true)
    }

    func testSurrogateBoundaryAndSummaryLimits() {
        var request = CliRequest(id: "p", key: "d:claude:s", tool: "Bash command", summary: "pwd", expiresAt: 100)
        for length in [3999, 4000] {
            request.detail = "pwd" + String(repeating: "x", count: length - 3)
            XCTAssertTrue(request.permissionContent.incomplete)
            XCTAssertFalse(request.permissionContent.canAllow(inConversation: false))
            XCTAssertFalse(request.permissionContent.canAllow(inConversation: true, always: true))
        }
        request.tool = "Bash"
        for text in [String(repeating: "x", count: 2047), String(repeating: "😀", count: 512)] {
            request.summary = text
            request.detail = nil
            XCTAssertEqual(request.permissionContent.result, .partial)
            request.detail = #"{"command":"pwd"}"#
            XCTAssertEqual(request.permissionContent.result, .full)
        }
    }

    func testSessionFiltersBeforeChoosingSecretAndMinimizedCard() {
        let first = CliRequest(id: "first", key: "a", tool: "Bash", expiresAt: 100)
        let second = CliRequest(id: "second", key: "a", tool: "Read", expiresAt: 100)
        let third = CliRequest(id: "third", key: "a", kind: .question, expiresAt: 100)
        let secret = CliRequest(id: "secret", key: "a", kind: .secretFill, expiresAt: 100)
        let expired = CliRequest(id: "expired", key: "a", kind: .secretReveal, expiresAt: 5)
        let saved = CliBoardWaitingSnooze.snooze(WaitingItem(first).board, in: [:], now: 2)
        let group = WaitingSessionCards([first, expired, second, secret, third].map { .init(view: $0) },
                                        snoozed: saved, now: 6)
        XCTAssertEqual(group.secrets.map(\.id), ["secret"])
        XCTAssertEqual(group.modal.map(\.id), ["second", "third"])
        XCTAssertEqual(group.selected("third")?.id, "third")
        XCTAssertEqual(group.selected("first")?.id, "second")
    }

    func testReconnectWaitsForCurrentSnapshotAndPreservesNewerPush() {
        var state = WaitingConnection()
        var store = CliRequestStore()
        let old = CliRequest(id: "old", key: "a", expiresAt: 100)
        let pushed = CliRequest(id: "new", key: "b", expiresAt: 100)
        store.mergePending([old])
        let previous = state.beginSnapshot()
        state.finishDirectory()
        state.reset()
        let current = state.beginSnapshot()
        state.apply([], epoch: previous, to: &store)
        XCTAssertFalse(state.ready)
        XCTAssertEqual(store.pendingViews(now: 5), [old])
        state.receivedRequests(for: "b")
        store.setPending("b", [pushed])
        state.receivedResolution(old.id)
        state.startDirectory()
        state.apply([old], epoch: current, to: &store)
        XCTAssertFalse(state.ready)
        state.finishDirectory()
        XCTAssertTrue(state.ready)
        XCTAssertEqual(store.pendingViews(now: 5), [pushed])
        state.reset()
        XCTAssertFalse(state.ready)
    }

    func testDirectoryFirstAndRetrySchedule() {
        var state = WaitingConnection()
        var store = CliRequestStore()
        state.finishDirectory()
        XCTAssertFalse(state.ready)
        XCTAssertEqual((0..<6).map { _ in state.failedAttempt() }, [1, 3, 8, 20, 30, 30])
        let epoch = state.beginSnapshot()
        state.apply([], epoch: epoch, to: &store)
        XCTAssertTrue(state.ready)
        state.startDirectory()
        XCTAssertFalse(state.ready)
        state.reset()
        state.finishDirectory()
        state.apply([], epoch: epoch, to: &store)
        XCTAssertFalse(state.ready)
        XCTAssertEqual(state.failedAttempt(), 1)
    }

    func testUnnumberedNotificationRequiresUniqueMatch() {
        var a = CliRequest(id: "a", key: "s", expiresAt: 100)
        a.mobilePreview = "git push origin alpha"
        var b = a
        b.id = "b"
        b.mobilePreview = "git push origin beta"
        let items = [WaitingItem(a), WaitingItem(b)]
        XCTAssertNil(WaitingNotification(key: "s", botID: nil).match(in: items))
        XCTAssertNil(WaitingNotification(key: "s", botID: nil, preview: "git push…").match(in: items))
        XCTAssertEqual(WaitingNotification(key: "s", botID: nil, preview: b.mobilePreview).match(in: items)?.request, b)
        XCTAssertEqual(WaitingNotification(key: "s", botID: nil, requestID: "a").match(in: items)?.request, a)
        let approvals = ["one", "two"].map { WaitingItem(Approval(row: ["id": .string($0), "bot_id": "bot"])) }
        XCTAssertNil(WaitingNotification(key: nil, botID: "bot").match(in: approvals))
        XCTAssertEqual(WaitingNotification(key: nil, botID: "bot", requestID: "two").match(in: approvals)?.id, "approval:two")
        XCTAssertNil(WaitingNotification(key: nil, botID: "bot", requestID: "gone").match(in: approvals))
    }
}
