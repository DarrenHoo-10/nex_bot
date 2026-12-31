import XCTest
@testable import NexClientKit

// Agent area: attention message parsing, badges, keyboard stepping,
// seen and draft endpoints and model lifecycle.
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
        dispatch: CliAttentionDispatch? = nil,
        error: String? = nil
    ) -> CliAttentionView {
        let defaultRanks: [CliAttentionPhase: Int] = [
            .error: 0, .needsYou: 10, .decide: 11, .asked: 15, .done: 20,
            .working: 30, .dispatched: 31, .reviewing: 32, .idle: 40,
        ]
        let r = rank ?? defaultRanks[phase] ?? 40
        let counted = phase == .error || phase == .needsYou || phase == .decide
        return CliAttentionView(key: key, phase: phase, rank: r, counted: counted, since: since, dispatch: dispatch, error: error)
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
                    // older Cores still send `owner`; it is ignored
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

        guard case .attention(let sessions, let needsYou, let unread, _)? = try parse(payload) else {
            return XCTFail("expected .attention message")
        }
        XCTAssertEqual(needsYou, 2)
        XCTAssertEqual(unread, 1)
        XCTAssertEqual(sessions.map(\.key), ["d1:claude:err", "d1:claude:decide", "d1:claude:minimal", "d1:claude:dispatch-minimal"])

        let err = sessions[0]
        XCTAssertEqual(err.phase, .error)
        XCTAssertEqual(err.error, "执行超时")
        XCTAssertNil(err.dispatch)

        let decide = sessions[1]
        XCTAssertEqual(decide.phase, .decide)
        XCTAssertEqual(decide.dispatch?.id, "disp-1")
        XCTAssertEqual(decide.dispatch?.status, .needsUser)
        XCTAssertEqual(decide.dispatch?.reworkCount, 1)
        XCTAssertEqual(decide.dispatch?.question, "可以合并吗？")
        XCTAssertEqual(decide.dispatch?.doneWhen, ["能切换会话", "可用键盘"])

        let minimal = sessions[2]
        XCTAssertEqual(minimal.phase, .done)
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
        guard case .attention(let sessions, _, _, _)? = try parse(withBadItem) else {
            return XCTFail("expected .attention")
        }
        XCTAssertEqual(sessions.count, 1)
        XCTAssertEqual(sessions[0].key, "d1:claude:ok")
        XCTAssertNil(sessions[0].error, "normal replies do not carry error text")
    }

    // MARK: Sorting & selection pinning

    func testAskedParsesAndSortsBetweenDecideAndDoneAsAnUnreadResult() throws {
        let done = cliSession("d1:claude:done", at: 300)
        let asked = cliSession("d1:claude:asked", at: 200)
        let decide = cliSession("d1:claude:decide", at: 100)
        let payload: [String: Any] = [
            "type": "attention", "needsYou": 1, "unread": 2,
            "sessions": [
                ["key": done.key, "phase": "done", "rank": 20, "counted": false, "since": 300],
                ["key": "d1:claude:future", "phase": "future", "rank": 12, "counted": false, "since": 1],
                ["key": asked.key, "phase": "asked", "rank": 15, "counted": false, "since": 200],
                ["key": decide.key, "phase": "decide", "rank": 11, "counted": true, "since": 100],
            ],
        ]
        guard case .attention(let views, let needsYou, let unread, _)? = try parse(payload) else {
            return XCTFail("expected .attention")
        }
        XCTAssertEqual(views.map(\.phase), [.done, .asked, .decide])
        let snapshot = CliAttentionSnapshot(sessions: views, needsYou: needsYou, unread: unread)
        let question = try XCTUnwrap(snapshot.byKey[asked.key])
        XCTAssertFalse(question.counted)
        XCTAssertEqual(CliAttention.badge(for: question), .tag(text: "在问你", tone: .done))
        let sorted = CliAttention.orderActive([done, asked, decide], attention: snapshot, selectedKey: nil, pin: nil)
        XCTAssertEqual(sorted.sessions.map(\.key), [decide.key, asked.key, done.key])
        XCTAssertEqual(CliAttention.foldedIndicator(active: [asked], attention: snapshot, legacyWaiting: { _ in false }), .done)
        XCTAssertTrue(CliAttentionFilter.done.matches(question.phase))
        var tracker = CliAttentionSeenTracker()
        XCTAssertEqual(tracker.begin(question), CliAttentionSeenKey(key: asked.key, since: 200))
        XCTAssertNil(tracker.begin(question))
    }

    func testOrderActiveSortsByRankThenSinceAndPinsSelectedSession() {
        let a = cliSession("d1:claude:a", at: 500, title: "甲")
        let b = cliSession("d1:claude:b", at: 499, title: "乙")
        let c = cliSession("d1:claude:c", at: 498, title: "丙")
        let d = cliSession("d1:claude:d", at: 497, title: "丁")
        let e = cliSession("d1:claude:e", state: .running, at: 496, title: "戊")

        // Without attention snapshot: fallback to lastActivityAt descending, pin cleared.
        let legacy = CliAttention.orderActive([c, a, b], attention: nil, selectedKey: b.key, pin: CliAttentionPin(key: b.key, index: 2))
        XCTAssertEqual(legacy.sessions.map(\.key), [a.key, b.key, c.key])
        XCTAssertNil(legacy.nextPin)

        // Initial snapshot: rank asc, then since desc (e defaults to rank 30).
        let snap1 = CliAttentionSnapshot(sessions: [
            view(c.key, phase: .reviewing, since: 100),
            view(b.key, phase: .done, since: 100),
            view(a.key, phase: .done, since: 200),
        ], needsYou: 0, unread: 2)
        let r1 = CliAttention.orderActive([a, b, c, e], attention: snap1, selectedKey: nil, pin: nil)
        XCTAssertEqual(r1.sessions.map(\.key), [a.key, b.key, e.key, c.key])
        XCTAssertNil(r1.nextPin)

        // Select "乙" (currently at index 1).
        let r2 = CliAttention.orderActive([a, b, c, e], attention: snap1, selectedKey: b.key, pin: r1.nextPin)
        XCTAssertEqual(r2.sessions.map(\.key), [a.key, b.key, e.key, c.key])
        XCTAssertEqual(r2.nextPin, CliAttentionPin(key: b.key, index: 1))

        // A legacy reviewing result drops "乙" to history (rank 40), "丁" becomes error (rank 0).
        // "乙" stays pinned at index 1 while still selected.
        let snap2 = CliAttentionSnapshot(sessions: [
            view(b.key, phase: .reviewing, since: 100),
            view(d.key, phase: .error, since: 100),
            view(a.key, phase: .done, since: 100),
            view(c.key, phase: .needsYou, since: 100),
        ], needsYou: 2, unread: 1)
        let r3 = CliAttention.orderActive([a, b, c, d, e], attention: snap2, selectedKey: b.key, pin: r2.nextPin)
        XCTAssertEqual(r3.sessions.map(\.key), [d.key, b.key, c.key, a.key, e.key])
        XCTAssertEqual(r3.nextPin, CliAttentionPin(key: b.key, index: 1))

        // Switch selection to "丁": "乙" unpins and falls back to its sorted position.
        let r4 = CliAttention.orderActive([a, b, c, d, e], attention: snap2, selectedKey: d.key, pin: r3.nextPin)
        XCTAssertEqual(r4.sessions.map(\.key), [d.key, c.key, a.key, e.key, b.key])
        XCTAssertEqual(r4.nextPin, CliAttentionPin(key: d.key, index: 0))

        // Select "乙" at index 4, then list shrinks to [b(error), e(running)]: pin clamps to end (index 1).
        let r5 = CliAttention.orderActive([a, b, c, d, e], attention: snap2, selectedKey: b.key, pin: r4.nextPin)
        XCTAssertEqual(r5.nextPin, CliAttentionPin(key: b.key, index: 4))
        let snap3 = CliAttentionSnapshot(sessions: [view(b.key, phase: .error, since: 200)], needsYou: 1, unread: 0)
        let r6 = CliAttention.orderActive([b, e], attention: snap3, selectedKey: b.key, pin: r5.nextPin)
        XCTAssertEqual(r6.sessions.map(\.key), [e.key, b.key])
        XCTAssertEqual(r6.nextPin, CliAttentionPin(key: b.key, index: 4))

        // Once selected "乙" is marked seen and turns idle (dropped from rawActive), it stays anchored at its pin
        // index while still selected, then drops out once selection moves elsewhere.
        let idleSnap = CliAttentionSnapshot(sessions: [
            view(a.key, phase: .done, since: 200),
            view(b.key, phase: .idle, since: 300),
            view(c.key, phase: .done, since: 100),
        ], needsYou: 0, unread: 2)
        let allByKey = Dictionary([a, b, c].map { ($0.key, $0) }, uniquingKeysWith: { first, _ in first })
        let held = CliAttention.orderActive([a, c], attention: idleSnap, selectedKey: b.key, pin: CliAttentionPin(key: b.key, index: 1), allSessions: allByKey)
        XCTAssertEqual(held.sessions.map(\.key), [a.key, b.key, c.key])
        XCTAssertEqual(held.nextPin, CliAttentionPin(key: b.key, index: 1))
        let released = CliAttention.orderActive([a, c], attention: idleSnap, selectedKey: c.key, pin: held.nextPin, allSessions: allByKey)
        XCTAssertEqual(released.sessions.map(\.key), [a.key, c.key])
        XCTAssertEqual(released.nextPin, CliAttentionPin(key: c.key, index: 1))
    }

    // MARK: Section count & folded indicator

    func testSectionCountAndFoldedIndicator() {
        let withNeeds = CliAttentionSnapshot(sessions: [
            view("d1:claude:a", phase: .error),
            view("d1:claude:b", phase: .done),
        ], needsYou: 3, unread: 1)
        let onlyDone = CliAttentionSnapshot(sessions: [
            view("d1:claude:b", phase: .done),
        ], needsYou: 0, unread: 1)

        XCTAssertEqual(CliAttention.sectionCount(activeCount: 8, folded: false, attention: withNeeds), 8)
        XCTAssertEqual(CliAttention.sectionCount(activeCount: 8, folded: true, attention: withNeeds), 3)
        XCTAssertEqual(CliAttention.sectionCount(activeCount: 2, folded: true, attention: onlyDone), 2)
        XCTAssertEqual(CliAttention.sectionCount(activeCount: 4, folded: true, attention: nil), 4)
        XCTAssertEqual(CliAttention.sectionCount(activeCount: 4, folded: false, attention: nil), 4)

        let a = cliSession("d1:claude:a", state: .idle)
        let b = cliSession("d1:claude:b", state: .waiting)
        XCTAssertEqual(CliAttention.foldedIndicator(active: [a, b], attention: withNeeds, legacyWaiting: { _ in false }), .needsYou)
        XCTAssertEqual(CliAttention.foldedIndicator(active: [b], attention: onlyDone, legacyWaiting: { _ in false }), .done)
        XCTAssertEqual(CliAttention.foldedIndicator(active: [a], attention: onlyDone, legacyWaiting: { _ in false }), .none)
        XCTAssertEqual(CliAttention.foldedIndicator(active: [a, b], attention: nil, legacyWaiting: { $0.state == .waiting }), .needsYou)
        XCTAssertEqual(CliAttention.foldedIndicator(active: [a], attention: nil, legacyWaiting: { $0.state == .waiting }), .none)
    }

    // MARK: Status badges

    func testAttentionBadgesForAllPhases() {
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .error)), .tag(text: "出错", tone: .danger))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .needsYou)), .tag(text: "等你处理", tone: .warn))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .needsYou), asked: 2), .tag(text: "等你处理 2", tone: .warn))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .decide)), .tag(text: "待你决定", tone: .warn))

        let d0 = CliAttentionDispatch(id: "d0", botId: "b1", title: "任务", status: .running, reworkCount: 0)
        let d1 = CliAttentionDispatch(id: "d1", botId: "b1", title: "任务", status: .running, reworkCount: 5)
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .dispatched, dispatch: d0)), .tag(text: "派活中", tone: .bot))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .dispatched, dispatch: d1)), .tag(text: "续派 5 次", tone: .bot))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .dispatched)), .tag(text: "派活中", tone: .bot))

        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .reviewing)), .tag(text: "已完成", tone: .success))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .completed)), .tag(text: "已完成", tone: .success))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .failed)), .tag(text: "失败", tone: .danger))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .cancelled)), .tag(text: "已取消", tone: .muted))
        XCTAssertEqual(CliAttention.badge(for: view("k", phase: .done)), .doneDot)
        XCTAssertNil(CliAttention.badge(for: view("k", phase: .working)))
        XCTAssertNil(CliAttention.badge(for: view("k", phase: .idle)))
    }

    func testEndedDispatchDoesNotKeepSessionActiveOrSuppressApproval() throws {
        let cases: [(String, CliAttentionPhase)] = [
            ("reviewing", .failed), ("accepted", .completed), ("completed", .completed),
            ("failed", .failed), ("cancelled", .cancelled),
        ]
        for (status, expected) in cases {
            func decode(_ phase: String) throws -> CliAttentionView {
                let raw = #"""
                {"key":"d:codex:s","phase":"\#(phase)","rank":11,"counted":true,"since":1,"turnReason":"interrupted",
                 "dispatch":{"id":"d","botId":"b","status":"\#(status)","result_reason":"error"}}
                """#
                return try JSONDecoder().decode(CliAttentionView.self, from: Data(raw.utf8))
            }
            let result = try decode(status == "reviewing" ? "reviewing" : "dispatched")
            XCTAssertNil(result.dispatch)
            XCTAssertEqual(result.phase, expected)
            XCTAssertEqual(result.rank, 40)
            XCTAssertFalse(result.counted)
            XCTAssertFalse(result.phase.isUnreadResult)
            XCTAssertEqual(CliAttention.badge(for: result, asked: 2), .tag(text: "等你处理 2", tone: .warn))
            let snapshot = CliAttentionSnapshot(sessions: [result], needsYou: 0, unread: 0)
            XCTAssertFalse(CliAttention.needsAttention(result.key, in: snapshot))
            XCTAssertEqual(try decode("decide").phase, expected)
            XCTAssertEqual(try decode("done").phase, .done)
            let pending = try decode("needs_you")
            XCTAssertNil(pending.dispatch)
            XCTAssertEqual(pending.phase, .needsYou)
            XCTAssertTrue(pending.counted)
            XCTAssertEqual(CliAttention.badge(for: pending), .tag(text: "等你处理", tone: .warn))
        }
    }

    func testDispatchResultPhasesWithoutDispatchMetadata() throws {
        let sessions: [[String: Any]] = ["completed", "failed", "cancelled", "accepted", "reviewing"].map { phase in
            ["key": "d:codex:\(phase)", "phase": phase, "turnReason": "interrupted", "rank": 32, "counted": false, "since": 123]
        }
        guard case .attention(let views, _, _, _)? = try parse([
            "type": "attention", "needsYou": 0, "unread": 0, "sessions": sessions,
        ]) else { return XCTFail("missing snapshot") }
        XCTAssertEqual(views.map(\.phase), [.completed, .failed, .cancelled, .completed, .cancelled])
        XCTAssertTrue(views.allSatisfy { $0.rank == 40 && $0.dispatch == nil })
    }

    // MARK: Seen deduplication

    func testPendingResultIsSilentAndSharesTheSeenTokenWithTheFinalResult() throws {
        let message = try parse([
            "type": "attention", "needsYou": 0, "unread": 0,
            "sessions": [
                ["key": "d1:claude:s1", "phase": "idle", "rank": 40, "counted": false, "since": 42, "pendingResult": true],
                ["key": "d1:claude:s2", "phase": "idle", "rank": 40, "counted": false, "since": 42],
            ],
        ])
        guard case .attention(let sessions, _, _, _)? = message, sessions.count == 2 else { return XCTFail("missing snapshot") }
        var tracker = CliAttentionSeenTracker()
        XCTAssertNil(CliAttention.badge(for: sessions[0]))
        XCTAssertEqual(tracker.begin(sessions[0]), CliAttentionSeenKey(key: "d1:claude:s1", since: 42))
        XCTAssertNil(tracker.begin(view("d1:claude:s1", phase: .error, since: 42)))
        XCTAssertNil(tracker.begin(sessions[1]))
    }

    func testSeenTrackerDeduplicatesAndAllowsRetryOnRollback() {
        var tracker = CliAttentionSeenTracker()
        let working = view("d1:claude:s1", phase: .working, since: 100)
        XCTAssertNil(tracker.begin(working), "working is not markable")

        let done1 = view("d1:claude:s1", phase: .done, since: 100)
        let token1 = tracker.begin(done1)
        XCTAssertEqual(token1, CliAttentionSeenKey(key: "d1:claude:s1", since: 100))
        XCTAssertNil(tracker.begin(done1), "same (key, since) must not fire twice")

        // Rollback after failure re-enables retry.
        tracker.rollback(token1!)
        XCTAssertEqual(tracker.begin(done1), token1)
        XCTAssertNil(tracker.begin(done1))

        // New since for same key fires again (e.g. later error turn).
        let err2 = view("d1:claude:s1", phase: .error, since: 200)
        XCTAssertEqual(tracker.begin(err2), CliAttentionSeenKey(key: "d1:claude:s1", since: 200))

        // Reset clears all history.
        tracker.reset()
        XCTAssertEqual(tracker.begin(done1), token1)
    }

    // MARK: Keyboard stepping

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

    // MARK: HTTP client endpoints

    func testAttentionEndpointsSendExpectedBodies() async throws {
        let core = StubCore()
        core.handle { _ in .json(["ok": true]) }
        let client = core.client()

        try await client.markSeen(key: "d1:claude:s1")
        try await client.markAllSeen()
        try await client.reportDraft(key: "d1:claude:s1", active: true)
        try await client.reportDraft(key: "d1:claude:s1", active: false)

        let seen = core.recorded("/api/cli-agents/seen")
        XCTAssertEqual(seen.count, 2)
        XCTAssertEqual(seen[0].method, "POST")
        XCTAssertEqual(seen[0].json["key"] as? String, "d1:claude:s1")
        XCTAssertNil(seen[0].json["all"])
        XCTAssertEqual(seen[1].json["all"] as? Bool, true)
        XCTAssertNil(seen[1].json["key"])

        let drafts = core.recorded("/api/cli-agents/draft")
        XCTAssertEqual(drafts.count, 2)
        XCTAssertEqual(drafts[0].method, "POST")
        XCTAssertEqual(drafts[0].json["key"] as? String, "d1:claude:s1")
        XCTAssertEqual(drafts[0].json["active"] as? Bool, true)
        XCTAssertEqual(drafts[1].json["active"] as? Bool, false)
    }

    // MARK: Model lifecycle & seen retry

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

    @MainActor
    func testModelMarkSeenIfNeededDeduplicatesAndRetriesOnFailure() async {
        let core = StubCore()
        core.handle { req in
            if req.path == "/api/cli-agents/seen" { return .json(["error": "offline"], status: 503) }
            return .json(["ok": true])
        }
        let defaults = UserDefaults(suiteName: "CliAttentionSeen-\(UUID().uuidString)")!
        let model = CliAgentsModel(client: { core.client() }, defaults: defaults)
        let done = view("d1:claude:s1", phase: .done, since: 100)

        // First call fails -> rolled back.
        let t1 = model.markSeenIfNeeded(done)
        XCTAssertNotNil(t1)
        // Concurrent call while first is in-flight is deduplicated.
        XCTAssertNil(model.markSeenIfNeeded(done))
        await t1?.value
        XCTAssertEqual(core.recorded("/api/cli-agents/seen").count, 1)

        // Retry after failure succeeds.
        core.handle { _ in .json(["ok": true]) }
        let t2 = model.markSeenIfNeeded(done)
        XCTAssertNotNil(t2)
        await t2?.value
        XCTAssertEqual(core.recorded("/api/cli-agents/seen").count, 2)

        // Subsequent call for same (key, since) is deduplicated.
        XCTAssertNil(model.markSeenIfNeeded(done))

        // Different since sends again.
        let t3 = model.markSeenIfNeeded(view("d1:claude:s1", phase: .error, since: 200))
        XCTAssertNotNil(t3)
        await t3?.value
        XCTAssertEqual(core.recorded("/api/cli-agents/seen").count, 3)
    }

    func testMobilePendingResultAndMobileCompletionsParseAndRespectSeenSource() async throws {
        let message = try parse([
            "type": "attention",
            "needsYou": 0,
            "unread": 0,
            "sessions": [
                ["key": "d1:claude:race", "phase": "idle", "rank": 40, "counted": false, "since": 100, "mobilePendingResult": true],
            ],
            "mobileCompletions": [
                ["key": "d1:claude:done", "phase": "done", "rank": 20, "counted": false, "since": 200, "mobileTitle": "主会话", "mobileSubtitle": "Studio Mac", "mobilePreview": "已完成"],
                ["key": "d1:claude:err", "phase": "error", "rank": 0, "counted": true, "since": 210, "mobileTitle": "部署任务", "mobilePreview": "构建失败", "error": "构建失败"],
            ],
        ])
        guard case .attention(let sessions, let needsYou, let unread, let mobileCompletions)? = message else {
            return XCTFail("expected .attention")
        }
        XCTAssertEqual(needsYou, 0)
        XCTAssertEqual(unread, 0)
        XCTAssertEqual(sessions.count, 1)
        XCTAssertTrue(sessions[0].mobilePendingResult)
        XCTAssertFalse(sessions[0].pendingResult)
        XCTAssertEqual(mobileCompletions.count, 2)
        XCTAssertEqual(mobileCompletions[0].key, "d1:claude:done")
        XCTAssertEqual(mobileCompletions[0].mobileSubtitle, "Studio Mac")
        XCTAssertEqual(mobileCompletions[0].mobilePreview, "已完成")
        XCTAssertEqual(mobileCompletions[1].key, "d1:claude:err")
        XCTAssertEqual(mobileCompletions[1].phase, .error)
        XCTAssertNil(mobileCompletions[1].mobileSubtitle)
        XCTAssertEqual(mobileCompletions[1].mobilePreview, "构建失败")

        var desktopTracker = CliAttentionSeenTracker()
        XCTAssertNil(desktopTracker.begin(sessions[0], source: .desktopAuto), "desktop must ignore mobilePendingResult")
        var mobileTracker = CliAttentionSeenTracker()
        XCTAssertEqual(
            mobileTracker.begin(sessions[0], source: .mobile),
            CliAttentionSeenKey(key: "d1:claude:race", since: 100)
        )

        let core = StubCore()
        core.handle { _ in .json(["ok": true]) }
        let client = core.client()
        try await client.markSeen(key: "d1:claude:race", source: .desktopAuto)
        try await client.markSeen(key: "d1:claude:race", source: .mobile)
        let seen = core.recorded("/api/cli-agents/seen")
        XCTAssertEqual(seen.count, 2)
        XCTAssertEqual(seen[0].json["source"] as? String, "desktop-auto")
        XCTAssertEqual(seen[1].json["source"] as? String, "mobile")
    }
}
