import XCTest
@testable import NexClientKit

final class PlushAvatarTests: XCTestCase {
    func testPlushAndCustomWireFormat() throws {
        XCTAssertEqual(PlushAvatar.allCases.map(\.rawValue), ["blue", "green", "apricot", "iris", "petal", "slate"])
        XCTAssertEqual(PlushAvatar.allCases.map(\.name), ["NexBot", "NexAgent", "杏糖", "紫苏", "桃桃", "墨团"])
        for avatar in PlushAvatar.allCases {
            let bytes = try JSONEncoder().encode(AppearanceChoice.plush(avatar))
            XCTAssertEqual(try JSONSerialization.jsonObject(with: bytes) as? [String: String], ["kind": "plush", "id": avatar.rawValue])
        }
        let custom = try JSONEncoder().encode(AppearanceChoice.custom("avatar_12345678"))
        XCTAssertEqual(try JSONSerialization.jsonObject(with: custom) as? [String: String], ["kind": "custom", "id": "avatar_12345678"])
        XCTAssertTrue(CoreClient.isValidCustomAvatarID("avatar_12345678"))
        XCTAssertFalse(CoreClient.isValidCustomAvatarID("short"))
        XCTAssertFalse(CoreClient.isValidCustomAvatarID("../secret/path"))
    }

    func testCompletionIsBriefAndDoesNotMaskNewWork() {
        let now = Date(timeIntervalSince1970: 100)
        func task(_ id: String, _ status: String, _ ended: Double?) -> AgentTask {
            AgentTask(row: ["id": .string(id), "bot_id": "b", "origin": "owner", "status": .string(status), "ended_at": ended.map { .number($0 * 1000) } ?? .null])
        }
        var state = WorkspaceState(sync: SyncIdentity(cursor: 1, privacyEpoch: 0, coreId: "fixture", bootId: "fixture"))
        state.tasks = [task("old", "succeeded", 90), task("just-done", "succeeded", 99)]
        XCTAssertEqual(state.avatarTask(botID: "b", now: now)?.id, "just-done")
        XCTAssertNil(state.avatarTask(botID: "b", now: now.addingTimeInterval(4)))
        XCTAssertNil(state.avatarTask(botID: "other", now: now))
        state.tasks.append(task("new", "running", nil))
        XCTAssertEqual(state.avatarTask(botID: "b", now: now)?.id, "new")
    }
}
