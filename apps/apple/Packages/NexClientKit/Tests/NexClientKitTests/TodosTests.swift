import XCTest
@testable import NexClientKit

final class TodosTests: XCTestCase {
    func testNewTodoDefaultsToToday() {
        XCTAssertEqual(TodoItem().date, TodoDates.key(Date()))
        XCTAssertEqual(TodoItem(date: "2026-11-10").date, "2026-11-10")
    }
    func testInboxSavesExplicitNullAndReadsAnEmptyString() throws {
        var item = TodoItem(date: "")
        item.version = 3
        func body(_ item: TodoItem) throws -> [String: Any] {
            let data = try JSONEncoder().encode(TodoSaveRequest(item: item))
            return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        }
        let inbox = try body(item)
        XCTAssertTrue(inbox["date"] is NSNull)
        XCTAssertEqual(inbox["version"] as? Int, 3)
        XCTAssertEqual(try JSONDecoder().decode(TodoItem.self, from: JSONEncoder().encode(item)).date, "")
        item.date = "2026-12-05"
        XCTAssertEqual(try body(item)["date"] as? String, item.date)
    }

    func testDailyGroupsUseShanghaiDayAndReviewTakesPrecedence() throws {
        let midnight = try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-12-04T16:00:00Z"))
        let today = TodoDates.key(midnight)
        XCTAssertEqual(today, "2026-12-05")
        var item = TodoItem(date: TodoDates.key(midnight.addingTimeInterval(-1)))
        XCTAssertEqual(item.dailyGroup(on: today), .overdue)
        item.status = "review"
        XCTAssertEqual(item.dailyGroup(on: today), .review)
        item.date = ""
        XCTAssertEqual(item.dailyGroup(on: today), .review)
        item.status = "todo"
        XCTAssertNil(item.dailyGroup(on: today))
        item.date = today
        XCTAssertEqual(item.dailyGroup(on: today), .today)
        item.status = "done"
        XCTAssertNil(item.dailyGroup(on: today))
    }

    @MainActor func testDailyPanelWritesDecodeAcknowledgement() async throws {
        let core = StubCore()
        core.handle { @Sendable _ in .json(["ok": true]) }
        let client = core.client()
        for action in [DailyPanelAction.shown, .disable, .enable] {
            try await client.setDailyPanel(action)
        }
        let posts = core.recorded("/api/todos/daily-panel")
        XCTAssertEqual(posts.map(\.method), ["POST", "POST", "POST"])
        XCTAssertEqual(posts.compactMap { $0.json["action"] as? String }, ["shown", "disable", "enable"])
    }

    @MainActor func testDailySnapshotRequiresCurrentDayCursorAndGeneration() async throws {
        let core = StubCore()
        let workspace = WorkspaceStore(client: core.client())
        func serve(_ date: String, cursor: Int = 1, epoch: Int = 0, fail: Bool = false) throws {
            var state = stateJSON(sync: syncJSON(cursor: cursor, epoch: epoch), bots: [])
            state["todoSummary"] = ["date": date, "overdue": 0, "dueToday": 1, "review": 0,
                                    "total": 1, "attention": false, "dailyPanel": true, "dailyPanelEnabled": true] as [String: Any]
            let item = try JSONSerialization.jsonObject(with: JSONEncoder().encode(TodoItem(date: date)))
            let stateResponse = StubResponse.json(state)
            let listResponse = fail ? StubResponse.json(["error": "忙"], status: 503) : .json(["items": [item]])
            core.handle { @Sendable request in
                request.path == "/api/state" ? stateResponse : listResponse
            }
        }
        try serve("2026-12-04")
        await workspace.refresh()
        try await workspace.loadTodos()
        try await workspace.loadTodos()
        XCTAssertEqual(core.recorded("/api/todos").count, 1)
        try serve("2026-12-05", fail: true)
        await workspace.refresh()
        XCTAssertNil(workspace.currentTodoItems)
        do { try await workspace.loadTodos(); XCTFail("Expected the read to fail") }
        catch { XCTAssertEqual(CoreError.wrap(error).status, 503) }
        XCTAssertNil(workspace.currentTodoItems)
        try serve("2026-12-05")
        try await workspace.loadTodos()
        XCTAssertEqual(workspace.currentTodoItems?.first?.date, "2026-12-05")
        try serve("2026-12-05", cursor: 2)
        await workspace.refresh()
        XCTAssertNil(workspace.currentTodoItems)
        try await workspace.loadTodos()
        try serve("2026-12-05", cursor: 2, epoch: 1)
        await workspace.refresh()
        XCTAssertNil(workspace.todoItems)
        XCTAssertNil(workspace.currentTodoItems)
    }

    func testBulkMoveMessageOnlyIncludesApplicableCounts() {
        var result = TodoMoveResult()
        result.moved = 3
        XCTAssertEqual(result.message, "已改到今天 3 项")
        result.failed = 1
        XCTAssertEqual(result.message, "已改到今天 3 项，1 项未能修改")
    }

    @MainActor func testBulkMoveSkipsLockedRowsAndReloadsOnConflict() async throws {
        let core = StubCore()
        let store = WorkspaceStore(client: core.client())
        var locked = TodoItem(date: "2026-12-01")
        locked.status = "running"
        locked.taskId = "active"
        var first = TodoItem(date: locked.date)
        first.version = 4
        var stale = TodoItem(date: locked.date)
        stale.version = 7
        let denied = TodoItem(date: locked.date)
        let untouched = TodoItem(date: locked.date)
        var updated = first
        updated.date = "2026-12-05"
        updated.version += 1
        let saved = try JSONSerialization.jsonObject(with: JSONEncoder().encode(updated))
        let rows = try JSONSerialization.jsonObject(with: JSONEncoder().encode([locked, updated, stale, untouched]))
        var state = stateJSON(bots: [])
        state["todoSummary"] = ["date": updated.date, "overdue": 3, "dueToday": 1, "review": 0,
                                "total": 4, "attention": true, "dailyPanel": false, "dailyPanelEnabled": true] as [String: Any]
        let stateResponse = StubResponse.json(state)
        let listResponse = StubResponse.json(["items": rows])
        let saveResponse = StubResponse.json(saved)
        let firstID = first.id
        core.handle { @Sendable request in
            switch request.path {
            case "/api/state": return stateResponse
            case "/api/todos": return listResponse
            case "/api/todos/save":
                if request.json["id"] as? String == denied.id { return .json(["error": "无权编辑"], status: 403) }
                if request.json["id"] as? String == firstID { return saveResponse }
                return .json(["error": "待办已变化"], status: 409)
            default: return .json([:], status: 404)
            }
        }
        await store.refresh()
        let result = try await store.moveTodosToToday([locked, denied, first, stale, untouched])
        XCTAssertEqual(result.moved, 1)
        XCTAssertEqual(result.failed, 2)
        XCTAssertEqual(result.unattempted, 1)
        XCTAssertEqual(result.message, "已改到今天 1 项，2 项未能修改，1 项需重试")
        let writes = core.recorded("/api/todos/save")
        XCTAssertEqual(writes.compactMap { $0.json["id"] as? String }, [denied.id, first.id, stale.id])
        XCTAssertEqual(writes.compactMap { $0.json["version"] as? Int }, [0, 4, 7])
        XCTAssertEqual(writes.compactMap { $0.json["date"] as? String }, Array(repeating: updated.date, count: 3))
        XCTAssertEqual(core.recorded("/api/todos").count, 1)
        XCTAssertEqual(store.currentTodoItems, [locked, updated, stale, untouched])
    }

    @MainActor func testBatchAbortsOnSessionExpiryAndCancellation() async throws {
        let core = StubCore()
        let store = WorkspaceStore(client: core.client())
        let state = snapshot(cursor: 1, rev: 4)
        core.handle { @Sendable request in
            if request.path == "/api/state" { return state }
            return .json(["error": "登录已过期"], status: 401)
        }
        await store.refresh()
        let items = [TodoItem(date: "2026-12-01"), TodoItem(date: "2026-12-02")]
        let cancelled = Task { @MainActor in try await store.moveTodosToToday(items) }
        cancelled.cancel()
        do {
            _ = try await cancelled.value
            XCTFail("Expected cancellation")
        } catch is CancellationError {}
        XCTAssertTrue(core.recorded("/api/todos/save").isEmpty)
        do {
            _ = try await store.moveTodosToToday(items)
            XCTFail("Expected the expired session to abort the batch")
        } catch { XCTAssertEqual(CoreError.wrap(error).status, 401) }
        XCTAssertEqual(core.recorded("/api/todos/save").count, 1)
        XCTAssertNil(store.state)
    }

    private static func waitFor(_ signal: XCTestExpectation) async {
        let result = await XCTWaiter.fulfillment(of: [signal], timeout: 3)
        XCTAssertEqual(result, .completed)
    }

    private func snapshot(cursor: Int, rev: Int?, date: String = "2026-12-05", epoch: Int = 0) -> StubResponse {
        var state = stateJSON(sync: syncJSON(cursor: cursor, epoch: epoch), bots: [])
        var summary: [String: Any] = ["date": date, "overdue": 0, "dueToday": 1, "review": 0, "total": 1,
                                      "attention": false, "dailyPanel": true, "dailyPanelEnabled": true]
        summary["rev"] = rev
        state["todoSummary"] = summary
        return .json(state)
    }

    @MainActor func testTodoRevisionIgnoresUnrelatedCursorChangesIncludingWhenZero() async throws {
        let core = StubCore()
        let store = WorkspaceStore(client: core.client())
        for (cursor, rev) in [(1, 0), (2, 0), (2, 1)] {
            let state = snapshot(cursor: cursor, rev: rev)
            core.handle { @Sendable r in r.path == "/api/state" ? state : .json(["items": []]) }
            await store.refresh()
            try await store.loadTodos()
            XCTAssertEqual(core.recorded("/api/todos").count, rev + 1)
        }
    }

    @MainActor func testCursorChurnPublishesFirstReadAndCoalescesLatestDemand() async throws {
        let core = StubCore()
        let store = WorkspaceStore(client: core.client())
        let first = XCTestExpectation(description: "First todo read started")
        let latest = XCTestExpectation(description: "Latest todo read started")
        let firstGate = AsyncStream<Void>.makeStream()
        let latestGate = AsyncStream<Void>.makeStream()
        defer { firstGate.continuation.finish(); latestGate.continuation.finish() }
        func serve(_ cursor: Int, _ item: TodoItem, _ release: AsyncStream<Void>, _ started: XCTestExpectation) throws {
            let state = snapshot(cursor: cursor, rev: nil)
            var response = StubResponse.json(["items": [try JSONSerialization.jsonObject(with: JSONEncoder().encode(item))]])
            response.release = release
            core.handle { @Sendable [response] request in
                if request.path == "/api/state" { return state }
                started.fulfill()
                return response
            }
        }
        let old = TodoItem(date: "2026-12-05"), new = TodoItem(date: "2026-12-05")
        try serve(1, old, firstGate.stream, first)
        await store.refresh()
        let original = Task { try await store.loadTodos() }
        await Self.waitFor(first)
        try serve(2, new, latestGate.stream, latest)
        await store.refresh()
        let waiting = XCTestExpectation(description: "A newer read is requested while the first is pending")
        let second = Task {
            waiting.fulfill()
            try await store.loadTodos()
        }
        await Self.waitFor(waiting)
        try serve(3, new, latestGate.stream, latest)
        await store.refresh()
        let third = Task { try await store.loadTodos() }
        firstGate.continuation.finish()
        try await original.value
        await Self.waitFor(latest)
        XCTAssertEqual(store.todoItems, [old], "The panel can capture a same-day response during churn")
        XCTAssertNil(store.currentTodoItems, "The old response cannot satisfy the new cursor")
        latestGate.continuation.finish()
        try await second.value
        try await third.value
        XCTAssertEqual(store.currentTodoItems, [new])
        XCTAssertEqual(core.recorded("/api/todos").count, 2)
    }

    @MainActor func testCancelledDemandDoesNotStartAnotherReadAfterDateChange() async throws {
        let core = StubCore()
        let store = WorkspaceStore(client: core.client())
        let started = XCTestExpectation(description: "Read started before rollover")
        let waiting = XCTestExpectation(description: "The new day has a waiting reader")
        let gate = AsyncStream<Void>.makeStream()
        defer { gate.continuation.finish() }
        var held = StubResponse.json(["items": []])
        held.release = gate.stream
        let old = snapshot(cursor: 1, rev: nil)
        core.handle { @Sendable [held] r in
            if r.path == "/api/state" { return old }
            started.fulfill()
            return held
        }
        await store.refresh()
        let initial = Task { try await store.loadTodos() }
        await Self.waitFor(started)
        let next = snapshot(cursor: 2, rev: nil, date: "2026-12-06")
        core.handle { @Sendable r in
            if r.path == "/api/state" { return next }
            XCTFail("No reader requested this follow-up")
            return .json(["items": []])
        }
        await store.refresh()
        let leaving = Task {
            waiting.fulfill()
            try await store.loadTodos()
        }
        await Self.waitFor(waiting)
        leaving.cancel()
        gate.continuation.finish()
        try await initial.value
        do { try await leaving.value; XCTFail("Expected cancellation") } catch is CancellationError {}
        XCTAssertNil(store.todoItems, "Yesterday's response cannot populate today's panel")
        XCTAssertEqual(core.recorded("/api/todos").count, 1)
    }

    @MainActor func testTodoMidnightGraceAndBoundedRetries() async throws {
        let now = try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-12-04T15:59:59Z"))
        var waits: [TimeInterval] = []
        var calls = 0
        try await TodoDates.refreshAtMidnight(after: now, serverDate: { "2026-12-04" },
            sleep: { waits.append($0) }, refresh: { calls += 1 })
        XCTAssertEqual(waits, [4, 30, 30, 30])
        XCTAssertEqual(calls, 4)

        waits = []
        calls = 0
        try await TodoDates.refreshAtMidnight(after: now.addingTimeInterval(2),
            serverDate: { calls == 1 ? "2026-12-04" : "2026-12-05" },
            sleep: { waits.append($0) }, refresh: { calls += 1 })
        XCTAssertEqual(waits, [2, 30])
        XCTAssertEqual(calls, 2)

        calls = 0
        do {
            try await TodoDates.refreshAtMidnight(after: now, serverDate: { "2026-12-04" },
                sleep: { if $0 == 30 { throw CancellationError() } }, refresh: { calls += 1 })
            XCTFail("Stopping the timer must cancel retries")
        } catch is CancellationError {}
        XCTAssertEqual(calls, 1)
    }

    @MainActor func testDraftsSurviveOfflineAndResetOnPrivacyChangeOrSessionEnd() async {
        let core = StubCore()
        let store = WorkspaceStore(client: core.client())
        let initial = snapshot(cursor: 1, rev: 1)
        core.handle { @Sendable _ in initial }
        await store.refresh()
        store.todoSearch = "搜索"
        store.todoQuickTitle = "草稿"
        store.todoQuickDate = ""
        store.offline()
        await store.refresh()
        XCTAssertEqual(store.todoSearch, "搜索")
        XCTAssertEqual(store.todoQuickTitle, "草稿")
        XCTAssertEqual(store.todoQuickDate, "")

        store.offline()
        let next = snapshot(cursor: 2, rev: 1, epoch: 2)
        core.handle { @Sendable _ in next }
        await store.refresh()
        XCTAssertEqual(store.todoSearch, "")
        XCTAssertEqual(store.todoQuickTitle, "")
        XCTAssertNil(store.todoQuickDate)
        store.todoQuickTitle = "仅当前账号可见"
        let other = WorkspaceStore(client: StubCore().client())
        XCTAssertEqual(other.todoQuickTitle, "")
        store.endSession(SessionEnd(message: "已退出", deleteCredential: true))
        XCTAssertEqual(store.todoQuickTitle, "")
    }

    @MainActor func testLegacySaveHasADateAndNoInboxCapability() async throws {
        let core = StubCore()
        let store = WorkspaceStore(client: core.client())
        let legacy = StubResponse.json(stateJSON(bots: []))
        let dated = TodoItem()
        let saved = StubResponse.json(try JSONSerialization.jsonObject(with: JSONEncoder().encode(dated)))
        core.handle { @Sendable r in
            switch r.path {
            case "/api/state": return legacy
            case "/api/todos/save": return saved
            default: return .json(["items": []])
            }
        }
        await store.refresh()
        XCTAssertFalse(store.supportsTodoInbox)
        try await store.saveTodo(TodoItem(date: ""))
        XCTAssertEqual(core.recorded("/api/todos/save").first?.json["date"] as? String, store.todoToday)
    }

    func testDailySnapshotSortsOverdueDatesAndKeepsReviewSeparate() {
        let later = TodoItem(date: "2026-12-04"), earlier = TodoItem(date: "2026-12-01")
        var review = TodoItem(date: earlier.date)
        review.status = "review"
        let groups = DailyTodoGroup.snapshot([later, review, earlier], on: "2026-12-05")
        XCTAssertEqual(groups[.overdue], [earlier.id, later.id])
        XCTAssertEqual(groups[.review], [review.id])
    }

    func testCalendarBoundaries() throws {
        let anchor = try XCTUnwrap(TodoDates.parse("2027-01-01"))
        XCTAssertEqual(TodoDates.days(anchor, period: "week").map(TodoDates.key), ["2026-12-28", "2026-12-29", "2026-12-30", "2026-12-31", "2027-01-01", "2027-01-02", "2027-01-03"])
        let november = try XCTUnwrap(TodoDates.parse("2026-11-15"))
        let month = TodoDates.days(november, period: "month").map(TodoDates.key)
        XCTAssertEqual(month.count, 42); XCTAssertEqual(month.first, "2026-10-26"); XCTAssertEqual(month.last, "2026-12-06")
        XCTAssertNil(TodoDates.parse("2026-02-30")); XCTAssertNotNil(TodoDates.parse("2024-02-29"))
    }
    func testRoundTripAndActionVersion() throws {
        var item = TodoItem(date: "2026-10-30"); item.title = "持久化待办"; item.version = 7; item.status = "review"
        item.steps = [TodoStep(text: "验收", done: true)]; item.result = "交付内容"
        let data = try JSONEncoder().encode(item)
        XCTAssertEqual(try JSONDecoder().decode(TodoItem.self, from: data), item)
        XCTAssertTrue(item.matches("running")); XCTAssertFalse(item.matches("done"))
        let action = try JSONSerialization.jsonObject(with: JSONEncoder().encode(TodoAction(item, action: "complete"))) as! [String: Any]
        XCTAssertEqual(action["version"] as? Int, 7); XCTAssertEqual(action["id"] as? String, item.id)
        XCTAssertEqual(action["action"] as? String, "complete")
    }

    func testTodoAttachmentsDecodeBackwardsCompatibleAndSaveRequestOmitsNilAttachmentIds() throws {
        // Older Core payload without `attachments` decodes cleanly with empty array.
        let legacyJSON = """
        {"id":"t1","title":"旧待办","description":"","owner":"me","date":"2026-12-16","priority":"普通","status":"todo","version":1,"steps":[],"result":"","log":[],"createdAt":0,"updatedAt":0}
        """
        let legacy = try JSONDecoder().decode(TodoItem.self, from: Data(legacyJSON.utf8))
        XCTAssertEqual(legacy.attachments, [])

        // New payload with `attachments` decodes all fields.
        let att = TodoAttachment(
            id: "att_1",
            name: "screenshot.png",
            mime: "image/png",
            size: 1024,
            url: "/api/attachments/att_1",
            previewUrl: "/api/attachments/att_1?preview=1&compact=1"
        )
        var withAtt = TodoItem(date: "2026-12-16")
        withAtt.title = "带图待办"
        withAtt.attachments = [att]
        let decoded = try JSONDecoder().decode(TodoItem.self, from: try JSONEncoder().encode(withAtt))
        XCTAssertEqual(decoded.attachments, [att])
        XCTAssertTrue(att.isImage)

        // Partial save with attachmentIds == nil omits key so Core preserves existing attachments.
        let partialBody = try JSONSerialization.jsonObject(with: JSONEncoder().encode(TodoSaveRequest(item: withAtt))) as! [String: Any]
        XCTAssertNil(partialBody["attachmentIds"])

        // Explicit attachmentIds is encoded when provided.
        let explicitBody = try JSONSerialization.jsonObject(with: JSONEncoder().encode(TodoSaveRequest(item: withAtt, attachmentIds: ["att_1"]))) as! [String: Any]
        XCTAssertEqual(explicitBody["attachmentIds"] as? [String], ["att_1"])
    }
}
