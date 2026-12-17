import XCTest
@testable import NexClientKit

// Agent area: attention message parsing, badges, keyboard stepping, owner choices,
// the draft endpoint and model lifecycle.
final class CliAttentionTests: XCTestCase {
    private func parse(_ object: [String: Any]) throws -> CliServerMessage? {
        let data = try JSONSerialization.data(withJSONObject: object)
        return CliServerMessage.parse(data)
    }

    private func view(
        _ key: String,
        phase: CliAttentionPhase,
        rank: Int? = nil,
        since: Int = 100,
        owner: CliAttentionOwner? = nil,
        dispatch: CliAttentionDispatch? = nil,
        error: String? = nil
    ) -> CliAttentionView {
        let defaultRanks: [CliAttentionPhase: Int] = [
            .error: 0, .needsYou: 10, .decide: 11, .done: 20,
            .working: 30, .dispatched: 31, .reviewing: 32, .idle: 40,
        ]
        let r = rank ?? defaultRanks[phase] ?? 40
        let counted = phase == .error || phase == .needsYou || phase == .decide
        return CliAttentionView(key: key, phase: phase, rank: r, counted: counted, since: since, owner: owner, dispatch: dispatch, error: error)
    }

    // MARK: Parsing

    func testParseAttentionSnapshotWithOptionalFieldsAndUnknownPhaseDropped() throws {
        let payload: [String: Any] = [
            "type": "attention",
            "needsYou": 2,
            "unread": 1,
            "sessions": [
                [
                    "key": "d1:claude:err",
                    "phase": "error",
                    "rank": 0,
                    "counted": true,
                    "since": 1000,
                    "owner": ["botId": "b1", "name": "阿青", "origin": "linked"],
                    "error": "执行超时",
                ],
                [
                    "key": "d1:claude:future",
                    "phase": "some_future_phase",
                    "rank": 5,
                    "counted": true,
                    "since": 1001,
                ],
                [
                    "key": "d1:claude:decide",
                    "phase": "decide",
                    "rank": 11,
                    "counted": true,
                    "since": 1002,
                    "owner": ["botId": "b2", "name": "主理人", "origin": "project"],
                    "dispatch": [
                        "id": "disp-1",
                        "botId": "b2",
                        "title": "核对导航",
                        "status": "needs_user",
                        "reworkCount": 1,
                        "question": "可以合并吗？",
                        "doneWhen": ["能切换会话", "可用键盘"],
                    ],
                ],
                [
                    "key": "d1:claude:minimal",
                    "phase": "done",
                    "rank": 20,
                    "counted": false,
                    "since": 1003,
                ],
                [
                    "key": "d1:claude:dispatch-minimal",
                    "phase": "dispatched",
                    "rank": 31,
                    "counted": false,
                    "since": 1004,
                    "dispatch": [
                        "id": "disp-2",
                        "botId": "b1",
                        "title": "修样式",
                        "status": "running",
                    ],
                ],
            ],
        ]

        guard case .attention(let sessions, let needsYou, let unread)? = try parse(payload) else {
            return XCTFail("expected .attention message")
        }
        XCTAssertEqual(needsYou, 2)
        XCTAssertEqual(unread, 1)
        XCTAssertEqual(sessions.map(\.key), ["d1:claude:err", "d1:claude:decide", "d1:claude:minimal", "d1:claude:dispatch-minimal"])

        let err = sessions[0]
        XCTAssertEqual(err.phase, .error)
        XCTAssertEqual(err.error, "执行超时")
        XCTAssertEqual(err.owner, CliAttentionOwner(botId: "b1", name: "阿青", origin: .linked))
        XCTAssertNil(err.dispatch)

        let decide = sessions[1]
        XCTAssertEqual(decide.phase, .decide)
        XCTAssertEqual(decide.owner?.origin, .project)
        XCTAssertEqual(decide.dispatch?.id, "disp-1")
        XCTAssertEqual(decide.dispatch?.status, .needsUser)
        XCTAssertEqual(decide.dispatch?.reworkCount, 1)
        XCTAssertEqual(decide.dispatch?.question, "可以合并吗？")
        XCTAssertEqual(decide.dispatch?.doneWhen, ["能切换会话", "可用键盘"])

        let minimal = sessions[2]
        XCTAssertEqual(minimal.phase, .done)
        XCTAssertNil(minimal.owner)
        XCTAssertNil(minimal.dispatch)
        XCTAssertNil(minimal.error)

        let dispatchMinimal = sessions[3]
        XCTAssertEqual(dispatchMinimal.dispatch?.reworkCount, 0)
        XCTAssertNil(dispatchMinimal.dispatch?.question)
        XCTAssertEqual(dispatchMinimal.dispatch?.doneWhen, [])
    }

    func testParseAttentionRejectsMissingTopLevelFieldsAndDropsInvalidItems() throws {
        XCTAssertNil(try parse(["type": "attention", "sessions": [], "needsYou": 0]))
        XCTAssertNil(try parse(["type": "attention", "sessions": [], "needsYou": -1, "unread": 0]))
        XCTAssertNil(try parse(["type": "attention", "needsYou": 0, "unread": 0]))

        let withBadItem: [String: Any] = [
            "type": "attention",
            "needsYou": 0,
            "unread": 1,
            "sessions": [
                NSNull(),
                ["key": "", "phase": "done", "rank": 20, "counted": false, "since": 1],
                ["key": "d1:claude:ok", "phase": "done", "rank": 20, "counted": false, "since": 2, "error": "ignored"],
            ],
        ]
        guard case .attention(let sessions, _, _)? = try parse(withBadItem) else {
            return XCTFail("expected .attention")
        }
        XCTAssertEqual(sessions.count, 1)
        XCTAssertEqual(sessions[0].key, "d1:claude:ok")
        XCTAssertNil(sessions[0].error, "error text is only kept for error phase")
    }

    // MARK: Status badges

    func testAttentionBadgesForAllPhases() {
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .error)), .tag(text: "出错", tone: .danger))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .needsYou)), .tag(text: "等你处理", tone: .warn))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .needsYou), asked: 2), .tag(text: "等你处理 2", tone: .warn))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .decide)), .tag(text: "待你决定", tone: .warn))

        let d0 = CliAttentionDispatch(id: "d0", botId: "b1", title: "任务", status: .running, reworkCount: 0)
        let d1 = CliAttentionDispatch(id: "d1", botId: "b1", title: "任务", status: .running, reworkCount: 1)
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .dispatched, dispatch: d0)), .tag(text: "派活中", tone: .bot))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .dispatched, dispatch: d1)), .tag(text: "返工 1/2", tone: .bot))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .dispatched)), .tag(text: "派活中", tone: .bot))

        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .reviewing)), .tag(text: "待验收", tone: .muted))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .done)), .doneDot)
        XCTAssertNil(CliAttention.badge(for: view("k", phase: .working)))
        XCTAssertNil(CliAttention.badge(for: view("k", phase: .idle)))
    }

    // MARK: Keyboard stepping & owner choices

    func testStepSessionCyclesVisibleKeysAndWraps() {
        let keys = ["k1", "k2", "k3"]
        XCTAssertEqual(CliAttention.stepSession(visibleKeys: keys, selectedKey: "k1", delta: 1), "k2")
        XCTAssertEqual(CliAttention.stepSession(visibleKeys: keys, selectedKey: "k3", delta: 1), "k1")
        XCTAssertEqual(CliAttention.stepSession(visibleKeys: keys, selectedKey: "k1", delta: -1), "k3")
        XCTAssertEqual(CliAttention.stepSession(visibleKeys: keys, selectedKey: nil, delta: 1), "k1")
        XCTAssertEqual(CliAttention.stepSession(visibleKeys: keys, selectedKey: nil, delta: -1), "k3")
        XCTAssertEqual(CliAttention.stepSession(visibleKeys: keys, selectedKey: "missing", delta: -1), "k3")
        XCTAssertNil(CliAttention.stepSession(visibleKeys: [], selectedKey: "k1", delta: 1))
    }

    func testOwnerChoicesExcludesCurrentAndKeepsOrder() {
        let b1 = Bot(row: ["id": "other", "name": "小林"])
        let b2 = Bot(row: ["id": "owner", "name": "阿青"])
        let b3 = Bot(row: ["id": "third", "name": "老周"])
        let choices = CliAttention.ownerChoices(bots: [b1, b2, b3], excluding: "owner")
        XCTAssertEqual(choices.map(\.id), ["other", "third"])
    }

    // MARK: HTTP client endpoints

    func testDraftEndpointSendsExpectedBodies() async throws {
        let core = StubCore()
        core.handle { _ in .json(["ok": true]) }
        let client = core.client()

        try await client.reportDraft(key: "d1:claude:s1", active: true)
        try await client.reportDraft(key: "d1:claude:s1", active: false)

        let drafts = core.recorded("/api/cli-agents/draft")
        XCTAssertEqual(drafts.count, 2)
        XCTAssertEqual(drafts[0].method, "POST")
        XCTAssertEqual(drafts[0].json["key"] as? String, "d1:claude:s1")
        XCTAssertEqual(drafts[0].json["active"] as? Bool, true)
        XCTAssertEqual(drafts[1].json["active"] as? Bool, false)
    }

    // MARK: Model lifecycle

    @MainActor
    func testModelClearsAttentionOnDisconnectReconnectAndAccountSwitch() async {
        let core = StubCore()
        core.handle { req in
            if req.path == "/api/cli-agents" { return .json(["devices": [], "sessions": [], "requests": []]) }
            return .json(["ok": true])
        }
        let s1 = FakeSocket(), s2 = FakeSocket()
        let supply = SocketSupply([s1, s2])
        let gate = SleepGate()
        @MainActor final class ScopeBox { var value: String? = "acct-1" }
        let scopeBox = ScopeBox()
        let defaults = UserDefaults(suiteName: "CliAttentionTests-\(UUID().uuidString)")!
        let model = CliAgentsModel(
            client: { core.client() },
            defaults: defaults,
            streamFactory: { _ in
                CliAgentStream(
                    requestProvider: { URLRequest(url: URL(string: "wss://core.test/api/cli-agents/stream")!) },
                    makeSocket: { supply.next($0) },
                    sleep: { try await gate.sleep($0) },
                    random: { 0 }
                )
            },
            cacheScope: { scopeBox.value }
        )
        model.start()
        await eventually { model.connected }
        XCTAssertNil(model.attention)

        s1.push([
            "type": "attention",
            "needsYou": 1,
            "unread": 0,
            "sessions": [
                ["key": "d1:claude:s1", "phase": "error", "rank": 0, "counted": true, "since": 500],
            ],
        ])
        await eventually { model.attention?.needsYou == 1 }
        XCTAssertEqual(model.attention?.byKey["d1:claude:s1"]?.phase, .error)

        // Disconnect clears attention snapshot to nil.
        s1.finish(code: 1001)
        await eventually { model.link == .reconnecting }
        XCTAssertNil(model.attention)

        // Reconnect and push new snapshot.
        await gate.releaseReconnect()
        await eventually { model.connected && supply.count >= 2 }
        s2.push(["type": "attention", "needsYou": 0, "unread": 1, "sessions": [
            ["key": "d1:claude:s1", "phase": "done", "rank": 20, "counted": false, "since": 600],
        ]])
        await eventually { model.attention?.unread == 1 }

        // Account switch clears attention snapshot.
        scopeBox.value = "acct-2"
        model.invalidateCachedTranscripts(waitForScope: false)
        XCTAssertNil(model.attention)
        model.stop()
    }
}
