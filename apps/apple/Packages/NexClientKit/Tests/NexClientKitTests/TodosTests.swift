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
                if request.json["id"] as? String == firstID { return saveResponse }
                return .json(["error": "待办已变化"], status: 409)
            default: return .json([:], status: 404)
            }
        }
        await store.refresh()
        do {
            try await store.moveTodosToToday([locked, first, stale, untouched])
            XCTFail("Expected a version conflict")
        } catch { XCTAssertEqual(CoreError.wrap(error).status, 409) }
        let writes = core.recorded("/api/todos/save")
        XCTAssertEqual(writes.compactMap { $0.json["id"] as? String }, [first.id, stale.id])
        XCTAssertEqual(writes.compactMap { $0.json["version"] as? Int }, [4, 7])
        XCTAssertEqual(writes.compactMap { $0.json["date"] as? String }, [updated.date, updated.date])
        XCTAssertEqual(core.recorded("/api/todos").count, 1)
        XCTAssertEqual(store.currentTodoItems, [locked, updated, stale, untouched])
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
}
