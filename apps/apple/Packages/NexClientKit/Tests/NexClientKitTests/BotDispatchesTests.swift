import XCTest
@testable import NexClientKit

// Bot dispatch cancel endpoint and Bot list helpers.
final class BotDispatchesTests: XCTestCase {
    private func decode<T: Decodable>(_ type: T.Type, _ object: Any) throws -> T {
        try JSONDecoder().decode(T.self, from: JSONSerialization.data(withJSONObject: object))
    }

    func testAgentSummaryWithAttentionAndPause() throws {
        let decoded = try decode(WorkspaceState.self, [
            "sync": ["coreId": "c", "bootId": "b"],
            "cliAgents": ["waiting": 1, "running": 0, "needsYou": 3, "paused": true],
        ])
        XCTAssertEqual(decoded.cliAgents?.paused, true)
        XCTAssertEqual(decoded.cliAgents?.needsYou, 3)
        XCTAssertEqual(decoded.cliAgents?.badge, 3)
        let old = try decode(CliAgentsSummary.self, ["waiting": 2, "running": 1])
        XCTAssertNil(old.needsYou)
        XCTAssertEqual(old.badge, 2, "older Cores fall back to waiting")
    }

    func testDispatchMarkerIncludesLegacyResultsAndFollowUps() {
        func state(_ event: String, reason: String = "end") -> CliBoardDispatchStatus {
            AgentMessage(row: ["cli_dispatch_event": .string(event), "cli_dispatch_reason": .string(reason)]).cliDispatchState
        }
        XCTAssertEqual(state("start"), .running)
        XCTAssertEqual(state("rework"), .running)
        XCTAssertEqual(state("question"), .needsUser)
        XCTAssertEqual(state("recovery"), .needsUser)
        XCTAssertEqual(state("accepted", reason: "error"), .completed)
        XCTAssertEqual(state("reviewing", reason: "interrupted"), .cancelled)
        XCTAssertEqual(state("result", reason: "error"), .failed)
        XCTAssertEqual(state("result"), .completed)
        XCTAssertEqual(state("failed"), .failed)
        XCTAssertEqual(AgentMessage(row: ["cli_dispatch_event": "interrupted"]).cliDispatchState, .cancelled)
    }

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

    func testFirstCreatedBotIdBreaksEqualTimestampTiesByLexicographicalId() {
        let botA = Bot(row: ["id": "bot-a", "name": "甲", "created_at": .number(1000)])
        let botB = Bot(row: ["id": "bot-b", "name": "乙", "created_at": .number(1000)])
        let botC = Bot(row: ["id": "bot-0", "name": "丙", "created_at": .number(2000)])

        // Equal created_at: order-independent tie-breaker picks the lexicographically smaller id.
        XCTAssertEqual(Bot.firstCreatedID(in: [botA, botB]), "bot-a")
        XCTAssertEqual(Bot.firstCreatedID(in: [botB, botA]), "bot-a")
        // Later created_at does not beat an earlier created_at even if its id sorts earlier.
        XCTAssertEqual(Bot.firstCreatedID(in: [botC, botB, botA]), "bot-a")
        XCTAssertEqual(Bot.firstCreatedID(in: [botB, botC, botA]), "bot-a")
        XCTAssertEqual(Bot.firstCreatedID(in: [botA, botC, botB]), "bot-a")
    }

    @MainActor
    func testCancelDispatchByCapturedIdKeepsOldIdAfterNewDispatchStartsOnSameSession() async throws {
        let core = StubCore()
        core.handle { _ in .json(["ok": true]) }
        let suite = "BotDispatchesTests-\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else {
            return XCTFail("failed to create isolated UserDefaults suite")
        }
        defer { defaults.removePersistentDomain(forName: suite) }

        let model = CliAgentsModel(client: { core.client() }, defaults: defaults)
        let sessionKey = "d1:claude:s1"
        let oldDispatch = CliAttentionDispatch(id: "disp-old", botId: "b1", title: "旧派活", status: .running)
        let newDispatch = CliAttentionDispatch(id: "disp-new", botId: "b1", title: "新派活", status: .running)

        // Initial attention snapshot shows disp-old; user opens the cancel confirmation and captures disp-old.
        model.handle(.message(.attention(
            sessions: [CliAttentionView(key: sessionKey, phase: .dispatched, rank: 31, counted: false, since: 100, dispatch: oldDispatch)],
            needsYou: 0,
            unread: 0
        )))
        let captured = try XCTUnwrap(model.attention?.byKey[sessionKey]?.dispatch)
        XCTAssertEqual(captured.id, "disp-old")

        // Before the user confirms, disp-old finishes and disp-new starts on the same session.
        model.handle(.message(.attention(
            sessions: [CliAttentionView(key: sessionKey, phase: .dispatched, rank: 31, counted: false, since: 200, dispatch: newDispatch)],
            needsYou: 0,
            unread: 0
        )))
        XCTAssertEqual(model.attention?.byKey[sessionKey]?.dispatch?.id, "disp-new")

        // Confirming cancels by the captured dispatch id without sending session key, leaving disp-new untouched.
        try await model.cancelDispatch(id: captured.id)
        let recorded = try XCTUnwrap(core.recorded("/api/bots/dispatches/cancel").first)
        XCTAssertEqual(recorded.json["id"] as? String, "disp-old")
        XCTAssertNil(recorded.json["key"], "cancel by id must not include session key")
    }
}
