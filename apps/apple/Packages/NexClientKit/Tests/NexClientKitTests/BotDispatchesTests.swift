import XCTest
@testable import NexClientKit

// Bot dispatch cancel endpoint and Bot list helpers.
final class BotDispatchesTests: XCTestCase {
    func testFirstCreatedBotIdIgnoresListOrder() {
        let newer = Bot(row: ["id": "b-new", "name": "总管", "created_at": .number(2000)])
        let olderFirst = Bot(row: ["id": "b-old", "name": "初始", "created_at": .number(1000)])
        XCTAssertEqual(Bot.firstCreatedID(in: [newer, olderFirst]), "b-old")
        let legacyA = Bot(row: ["id": "legacy-1", "name": "一"])
        let legacyB = Bot(row: ["id": "legacy-2", "name": "二"])
        XCTAssertEqual(Bot.firstCreatedID(in: [legacyA, legacyB]), "legacy-1")
        XCTAssertNil(Bot.firstCreatedID(in: []))
    }

    func testCancelDispatchSendsIdOrKey() async throws {
        let core = StubCore()
        core.handle { _ in .json(["ok": true]) }
        let client = core.client()
        try await client.cancelBotDispatch(id: "disp-1")
        XCTAssertEqual(core.recorded("/api/bots/dispatches/cancel").first?.json["id"] as? String, "disp-1")
        XCTAssertNil(core.recorded("/api/bots/dispatches/cancel").first?.json["key"])
        try await client.cancelBotDispatch(key: "d1:claude:s1")
        XCTAssertEqual(core.recorded("/api/bots/dispatches/cancel").last?.json["key"] as? String, "d1:claude:s1")
    }
}
