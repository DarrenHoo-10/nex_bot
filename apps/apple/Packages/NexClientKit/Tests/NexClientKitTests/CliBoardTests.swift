import XCTest
@testable import NexClientKit

// Agent area phase 3: task board decoding (including malformed items), grouping,
// dependency title resolution, dispatch/team linking, debounce, polling and lifecycle clearing.

private final class AtomicCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var value: Int

    init(_ initial: Int = 0) { value = initial }

    func next(step: Int = 1) -> Int {
        lock.withLock {
            value += step
            return value
        }
    }
}

private final class BoardSleepGate: @unchecked Sendable {
    private struct Waiter {
        let id: UUID
        let duration: Duration
        let continuation: CheckedContinuation<Void, Error>
    }

    private let lock = NSLock()
    private var waiters: [Waiter] = []
    private var cancelledIds: Set<UUID> = []

    func sleep(_ duration: Duration) async throws {
        let id = UUID()
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
                let shouldCancel: Bool = lock.withLock {
                    if Task.isCancelled || cancelledIds.remove(id) != nil {
                        return true
                    }
                    waiters.append(Waiter(id: id, duration: duration, continuation: continuation))
                    return false
                }
                if shouldCancel {
                    continuation.resume(throwing: CancellationError())
                }
            }
        } onCancel: {
            let waiter: Waiter? = lock.withLock {
                if let idx = waiters.firstIndex(where: { $0.id == id }) {
                    return waiters.remove(at: idx)
                }
                cancelledIds.insert(id)
                return nil
            }
            waiter?.continuation.resume(throwing: CancellationError())
        }
    }

    func activeCount(for duration: Duration) -> Int {
        lock.withLock { waiters.filter { $0.duration == duration }.count }
    }

    func release(duration: Duration) -> Bool {
        let waiter: Waiter? = lock.withLock {
            guard let idx = waiters.firstIndex(where: { $0.duration == duration }) else { return nil }
            return waiters.remove(at: idx)
        }
        waiter?.continuation.resume(returning: ())
        return waiter != nil
    }

    func releaseAll() {
        let pending: [Waiter] = lock.withLock {
            let copy = waiters
            waiters.removeAll()
            return copy
        }
        for w in pending { w.continuation.resume(returning: ()) }
    }
}

final class CliBoardTests: XCTestCase {
    private func decodeBoard(_ object: [String: Any]) throws -> CliBoard {
        let data = try JSONSerialization.data(withJSONObject: object)
        return try JSONDecoder().decode(CliBoard.self, from: data)
    }

    // MARK: Decoding (tolerant of malformed entries)

    func testDecodeBoardDropsMalformedEntriesAndDefaultsOptionalFields() throws {
        let payload: [String: Any] = [
            "at": 1_760_000_000_000,
            "dispatches": [
                NSNull(),
                ["id": "", "botId": "b1", "botName": "阿青", "sessionKey": "d1:claude:s1", "title": "坏id", "status": "running"],
                ["id": "d-bad-key", "botId": "b1", "botName": "阿青", "sessionKey": "invalid-key", "title": "坏key", "status": "running"],
                ["id": "d-bad-status", "botId": "b1", "botName": "阿青", "sessionKey": "d1:claude:s1", "title": "未知状态", "status": "future_state"],
                [
                    "id": "d1",
                    "botId": "b1",
                    "botName": "阿青",
                    "sessionKey": "d1:claude:s1",
                    "title": "重构导航",
                    "status": "needs_user",
                    "reworkCount": 1,
                    "doneWhen": ["能切页", 123, "  ", "无警告"],
                    "question": "需要保留旧路由吗？",
                    "teamRunId": "run-1",
                    "teamRunIds": ["run-old", "run-1"],
                    "checks": [
                        ["item": "git:clean", "ok": true, "detail": ""],
                        ["item": "git:pushed", "ok": false, "detail": "当前分支没有上游分支"],
                        ["item": "file:out", "ok": NSNull(), "detail": "设备离线，未检查"],
                        ["item": "bad", "ok": "yes"],
                    ],
                    "createdAt": 1_759_999_000_000,
                    "updatedAt": 1_759_999_900_000,
                ],
                [
                    "id": "d2",
                    "botId": "b2",
                    "sessionKey": "d1:codex:s2",
                    "title": "历史派活",
                    "status": "accepted",
                    "reworkCount": -3,
                ],
            ],
            "runs": [
                NSNull(),
                ["id": "", "leadKey": "d1:claude:s1", "status": "active"],
                ["id": "bad-lead", "leadKey": "not-a-key", "status": "active"],
                ["id": "bad-status", "leadKey": "d1:claude:s1", "status": "unknown"],
                [
                    "id": "run-1",
                    "leadKey": "d1:claude:s1",
                    "title": "并行重构",
                    "status": "active",
                    "heldCount": 2,
                    "tasks": [
                        NSNull(),
                        ["id": "", "title": "空id", "status": "running"],
                        ["id": "bad-task-status", "title": "未知状态", "status": "bogus"],
                        [
                            "id": "t1",
                            "title": "模型层",
                            "role": "实现",
                            "status": "succeeded",
                            "workerName": "codex-1",
                            "sessionKey": "d1:codex:w1",
                            "after": [],
                            "note": "完成",
                            "rounds": 2,
                            "updatedAt": 1_759_999_500_000,
                        ],
                        [
                            "id": "t2",
                            "title": "视图层",
                            "status": "waiting",
                            "sessionKey": NSNull(),
                            "after": ["t1", 99, "  "],
                            "rounds": 0,
                        ],
                        [
                            "id": "t3",
                            "title": "单测",
                            "status": "failed",
                            "workerName": "claude-2",
                            "sessionKey": "bad-session-key",
                            "note": "编译失败",
                        ],
                    ],
                    "createdAt": 1_759_999_100_000,
                    "updatedAt": 1_759_999_800_000,
                ],
                [
                    "id": "run-2",
                    "leadKey": "d1:claude:s3",
                    "status": "finished",
                    "summary": "全部交付完成",
                    "heldCount": 0,
                    "finishedAt": 1_759_998_000_000,
                ],
            ],
        ]

        let board = try decodeBoard(payload)
        XCTAssertEqual(board.at, 1_760_000_000_000)

        XCTAssertEqual(board.dispatches.map(\.id), ["d1", "d2"])
        let d1 = board.dispatches[0]
        XCTAssertEqual(d1.botName, "阿青")
        XCTAssertEqual(d1.status, .needsUser)
        XCTAssertEqual(d1.reworkCount, 1)
        XCTAssertEqual(d1.doneWhen, ["能切页", "无警告"])
        XCTAssertEqual(d1.question, "需要保留旧路由吗？")
        XCTAssertEqual(d1.teamRunId, "run-1")
        XCTAssertEqual(d1.teamRunIds, ["run-old", "run-1"])
        XCTAssertEqual(board.dispatchByTeamRunId()["run-old"]?.id, d1.id)
        XCTAssertEqual(d1.checks.map(\.label), ["✓ git:clean", "✗ git:pushed · 当前分支没有上游分支", "file:out · 设备离线，未检查"])

        let d2 = board.dispatches[1]
        XCTAssertEqual(d2.botName, "b2")
        XCTAssertEqual(d2.status, .completed)
        XCTAssertEqual(d2.reworkCount, 0)
        XCTAssertEqual(d2.doneWhen, [])
        XCTAssertTrue(d2.checks.isEmpty)
        XCTAssertNil(d2.question)
        XCTAssertNil(d2.teamRunId)

        XCTAssertEqual(board.runs.map(\.id), ["run-1", "run-2"])
        let run1 = board.runs[0]
        XCTAssertEqual(run1.heldCount, 2)
        XCTAssertEqual(run1.tasks.map(\.id), ["t1", "t2", "t3"])
        XCTAssertEqual(run1.tasks[0].sessionKey, "d1:codex:w1")
        XCTAssertEqual(run1.tasks[0].rounds, 2)
        XCTAssertNil(run1.tasks[1].sessionKey)
        XCTAssertEqual(run1.tasks[1].after, ["t1"])
        XCTAssertNil(run1.tasks[2].sessionKey, "invalid task sessionKey falls back to nil")
        XCTAssertEqual(run1.tasks[2].note, "编译失败")

        let run2 = board.runs[1]
        XCTAssertEqual(run2.title, "协作")
        XCTAssertNil(run2.heldCount)
        XCTAssertEqual(run2.summary, "全部交付完成")
        XCTAssertEqual(run2.finishedAt, 1_759_998_000_000)
    }

    // MARK: Grouping, Dependencies & Linking

    func testCurrentAndLegacyResultsGoToHistoryEvenAfterManyFollowUps() throws {
        let rows: [[String: Any]] = [
            ["id": "done", "status": "completed", "reworkCount": 6],
            ["id": "failed", "status": "failed"],
            ["id": "accepted", "status": "accepted", "resultReason": "error"],
            ["id": "old", "status": "reviewing"],
            ["id": "error", "status": "reviewing", "result_reason": "error"],
            ["id": "stop", "status": "reviewing", "reason": "interrupted"],
            ["id": "again", "status": "running", "reworkCount": 7],
        ]
        let dispatches = rows.map { $0.merging(["botId": "b", "sessionKey": "d:codex:s"]) { old, _ in old } }
        let board = try decodeBoard(["dispatches": dispatches])
        let history = CliBoardRows(board, tab: .ended, snoozed: [:], now: 0)
        XCTAssertEqual(history.dispatches.map(\.status), [.completed, .failed, .completed, .completed, .failed, .cancelled])
        XCTAssertEqual(history.dispatches.first?.reworkCount, 6)
        XCTAssertEqual(board.section(for: .open).dispatches.map(\.id), ["again"])
        XCTAssertEqual(board.section(for: .open).dispatches.first?.reworkCount, 7)
        XCTAssertEqual(board.openCount, 1)
    }

    func testGroupingOpenAndEndedDispatchesAndRuns() {
        let board = CliBoard(
            dispatches: [
                CliBoardDispatch(id: "d-run", botId: "b1", botName: "甲", sessionKey: "d1:claude:s1", title: "进行", status: .running),
                CliBoardDispatch(id: "d-rev", botId: "b1", botName: "甲", sessionKey: "d1:claude:s2", title: "旧结果", status: .reviewing),
                CliBoardDispatch(id: "d-usr", botId: "b1", botName: "甲", sessionKey: "d1:claude:s3", title: "决策", status: .needsUser),
                CliBoardDispatch(id: "d-acc", botId: "b1", botName: "甲", sessionKey: "d1:claude:s4", title: "通过", status: .accepted),
                CliBoardDispatch(id: "d-can", botId: "b1", botName: "甲", sessionKey: "d1:claude:s5", title: "取消", status: .cancelled),
            ],
            runs: [
                CliBoardRun(id: "r-act", leadKey: "d1:claude:s1", title: "运行中", status: .active),
                CliBoardRun(id: "r-pau", leadKey: "d1:claude:s2", title: "已暂停", status: .paused),
                CliBoardRun(id: "r-fin", leadKey: "d1:claude:s3", title: "已完成", status: .finished),
                CliBoardRun(id: "r-can", leadKey: "d1:claude:s4", title: "已结束", status: .cancelled),
            ],
            at: 1_000
        )

        let groups = board.grouped()
        XCTAssertEqual(groups.open.dispatches.map(\.id), ["d-run", "d-usr"])
        XCTAssertEqual(groups.open.runs.map(\.id), ["r-act", "r-pau"])
        XCTAssertEqual(groups.open.count, 4)
        XCTAssertEqual(board.openCount, 4)

        XCTAssertEqual(groups.ended.dispatches.map(\.id), ["d-rev", "d-acc", "d-can"])
        XCTAssertEqual(groups.ended.runs.map(\.id), ["r-fin", "r-can"])
        XCTAssertEqual(groups.ended.count, 5)

        XCTAssertEqual(board.section(for: .open), groups.open)
        XCTAssertEqual(board.section(for: .ended), groups.ended)
        XCTAssertTrue(CliBoard.empty.section(for: .open).isEmpty)
        XCTAssertEqual(CliBoardDispatchStatus.running.label, "派活中")
        XCTAssertEqual(CliBoardDispatchStatus.reviewing.label, "已完成")
        XCTAssertEqual(CliBoardDispatchStatus.accepted.label, "已完成")
        XCTAssertEqual(CliBoardDispatchStatus.failed.label, "失败")
    }

    func testTaskDependencyTitlesAndWaitingText() {
        let t1 = CliBoardTask(id: "t1", title: "后端接口", status: .succeeded)
        let t2 = CliBoardTask(id: "t2", title: "数据迁移", status: .running)
        let t3 = CliBoardTask(id: "t3", title: "前端联调", status: .waiting, after: ["t1", "t2", "t1", " ", "missing-id"])
        let t4 = CliBoardTask(id: "t4", title: "无需等待", status: .waiting, after: [])
        let t5 = CliBoardTask(id: "t5", title: "已就绪", status: .ready, after: ["t1"])
        let run = CliBoardRun(id: "r1", leadKey: "d1:claude:s1", tasks: [t1, t2, t3, t4, t5])

        XCTAssertEqual(run.dependencyTitles(for: t3), ["后端接口", "数据迁移", "missing-id"])
        XCTAssertEqual(run.waitingText(for: t3), "等 后端接口、数据迁移、missing-id")
        XCTAssertNil(run.waitingText(for: t4))
        XCTAssertNil(run.waitingText(for: t5), "waitingText only applies while task status is .waiting")
    }

    func testExplicitBoardLinksOverrideSessionReuseAndFilterMismatchedTasks() throws {
        let rows: [[String: Any]] = [
            ["id": "r1", "leadKey": "d:codex:s", "status": "finished", "dispatchId": "old",
             "tasks": [
                ["id": "owned", "status": "succeeded", "runId": "r1", "dispatchId": "old"],
                ["id": "legacy", "status": "waiting"],
                ["id": "other", "status": "running", "runId": "r2"],
                ["id": "stale", "status": "running", "dispatchId": "new"],
                ["id": "invalid", "status": "running", "dispatchId": " old"],
             ]],
            ["id": "r2", "leadKey": "d:codex:s", "status": "active", "dispatchId": "outside"],
        ]
        let board = try decodeBoard([
            "runs": rows,
            "dispatches": [
                ["id": "old", "botId": "b", "sessionKey": "d:codex:s", "status": "accepted"],
                ["id": "new", "botId": "b", "sessionKey": "d:codex:s", "status": "running", "teamRunIds": ["r1", "r2"]],
            ] as [[String: Any]],
        ])
        let run = try XCTUnwrap(board.runs.first { $0.id == "r1" })
        XCTAssertEqual(run.tasks.map(\.id), ["owned", "legacy"])
        XCTAssertEqual(board.drivingDispatch(for: run)?.id, "old")
        XCTAssertNil(board.dispatchByTeamRunId()["r2"])
        let old = try XCTUnwrap(board.dispatches.first { $0.id == "old" })
        let new = try XCTUnwrap(board.dispatches.first { $0.id == "new" })
        XCTAssertEqual(board.linkedRun(for: old)?.id, "r1")
        XCTAssertNil(board.linkedRun(for: new))
    }

    func testDispatchAndTeamRunLinkingPrefersOpenThenNewest() {
        let endedOld = CliBoardDispatch(id: "d-old", botId: "b1", botName: "旧Bot", sessionKey: "d1:claude:s1", title: "旧派活", status: .accepted, teamRunId: "r1", updatedAt: 900)
        let openNew = CliBoardDispatch(id: "d-open", botId: "b2", botName: "新Bot", sessionKey: "d1:claude:s1", title: "新派活", status: .running, teamRunId: "r1", updatedAt: 500)
        let endedNewer = CliBoardDispatch(id: "d-ended-newer", botId: "b3", botName: "更新Bot", sessionKey: "d1:claude:s2", title: "最新已结束", status: .cancelled, teamRunId: "r2", updatedAt: 800)
        let endedOlder = CliBoardDispatch(id: "d-ended-older", botId: "b3", botName: "较旧Bot", sessionKey: "d1:claude:s2", title: "较旧已结束", status: .accepted, teamRunId: "r2", updatedAt: 400)
        let r1 = CliBoardRun(id: "r1", leadKey: "d1:claude:s1", status: .active)
        let r2 = CliBoardRun(id: "r2", leadKey: "d1:claude:s2", status: .finished)
        let r3 = CliBoardRun(id: "r3", leadKey: "d1:claude:s3", status: .active)

        let board = CliBoard(dispatches: [endedOld, openNew, endedOlder, endedNewer], runs: [r1, r2, r3], at: 1_000)

        XCTAssertEqual(board.drivingDispatch(for: r1)?.id, "d-open")
        XCTAssertEqual(board.drivingDispatch(for: r2)?.id, "d-ended-newer")
        XCTAssertNil(board.drivingDispatch(for: r3))
        XCTAssertEqual(board.linkedRun(for: openNew)?.id, "r1")
        XCTAssertNil(board.linkedRun(for: CliBoardDispatch(id: "d-x", botId: "b1", botName: "x", sessionKey: "d1:claude:s9", title: "x", status: .running, teamRunId: "absent")))
    }

    func testSidebarOpenBadgeCountAndRelativeTime() {
        let attention = CliAttentionSnapshot(sessions: [
            CliAttentionView(
                key: "d1:claude:s1",
                phase: .dispatched,
                rank: 31,
                counted: false,
                since: 100,
                dispatch: CliAttentionDispatch(id: "disp-1", botId: "b1", title: "一", status: .running)
            ),
            CliAttentionView(
                key: "d1:claude:s2",
                phase: .reviewing,
                rank: 32,
                counted: false,
                since: 100,
                dispatch: CliAttentionDispatch(id: "disp-2", botId: "b1", title: "二", status: .reviewing)
            ),
            CliAttentionView(
                key: "d1:claude:s3",
                phase: .decide,
                rank: 11,
                counted: true,
                since: 100,
                dispatch: CliAttentionDispatch(id: "disp-3", botId: "b1", title: "三", status: .needsUser)
            ),
            CliAttentionView(key: "d1:claude:s4", phase: .working, rank: 30, counted: false, since: 100),
        ], needsYou: 1, unread: 0)

        let teams = [
            CliTeamRunView(id: "r1", leadKey: "d1:claude:s1", status: .active),
            CliTeamRunView(id: "r2", leadKey: "d1:claude:s2", status: .paused),
            CliTeamRunView(id: "r3", leadKey: "d1:claude:s3", status: .finished),
            CliTeamRunView(id: "r4", leadKey: "d1:claude:s4", status: .cancelled),
        ]

        XCTAssertEqual(CliBoard.openBadgeCount(attention: attention, teams: teams), 4)
        XCTAssertEqual(CliBoard.openBadgeCount(attention: nil, teams: teams), 2)
        XCTAssertEqual(CliBoard.openBadgeCount(attention: nil, teams: []), 0)

        let now = 10_000_000_000
        XCTAssertEqual(CliBoard.relativeTime(0, now: now), "")
        XCTAssertEqual(CliBoard.relativeTime(now - 10_000, now: now), "刚刚")
        XCTAssertEqual(CliBoard.relativeTime(now - 5 * 60_000, now: now), "5 分钟前")
        XCTAssertEqual(CliBoard.relativeTime(now - 3 * 3_600_000, now: now), "3 小时前")
        XCTAssertEqual(CliBoard.relativeTime(now - 2 * 86_400_000, now: now), "2 天前")
    }

    // MARK: HTTP Client

    func testClientBoardEndpointFetchesAndDecodes() async throws {
        let core = StubCore()
        core.handle { req in
            if req.path == "/api/cli-agents/board" {
                return .json([
                    "at": 12345,
                    "dispatches": [
                        ["id": "d1", "botId": "b1", "botName": "主理人", "sessionKey": "d1:claude:s1", "title": "修 bug", "status": "running"],
                    ],
                    "runs": [],
                ])
            }
            return .json(["error": "unexpected"], status: 500)
        }

        let board = try await core.client().board()
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 1)
        XCTAssertEqual(core.recorded("/api/cli-agents/board").first?.method, "GET")
        XCTAssertEqual(board.at, 12345)
        XCTAssertEqual(board.dispatches.map(\.id), ["d1"])
    }

    nonisolated private static func makeBoardHandler(counter: AtomicCounter, step: Int) -> (RecordedRequest) -> StubResponse {
        { req in
            if req.path == "/api/cli-agents" { return .json(["devices": [], "sessions": [], "requests": []]) }
            if req.path == "/api/cli-agents/board" {
                let at = counter.next(step: step)
                return .json(["at": at, "dispatches": [], "runs": []])
            }
            return .json(["ok": true])
        }
    }

    nonisolated private static func makeBoardResponseHandler(_ response: @escaping @Sendable () -> StubResponse) -> (RecordedRequest) -> StubResponse {
        { req in
            if req.path == "/api/cli-agents/board" { return response() }
            return .json(["ok": true])
        }
    }

    nonisolated private static func makeBoardAnswerHandler(counter: AtomicCounter, step: Int) -> (RecordedRequest) -> StubResponse {
        { req in
            if req.path == "/api/cli-agents" { return .json(["devices": [], "sessions": [], "requests": []]) }
            if req.path == "/api/cli-agents/board" {
                let at = counter.next(step: step)
                return .json(["at": at, "dispatches": [], "runs": [], "waiting": []])
            }
            if req.path == "/api/cli-agents/answer" {
                return .json(["outcome": "ok"])
            }
            return .json(["ok": true])
        }
    }

    // MARK: Model Debounce, Polling & Lifecycle

    @MainActor
    func testModelDebouncesBurstEventsAndPollsOnlyWhileVisible() async {
        let core = StubCore()
        let counter = AtomicCounter(0)
        core.handle(Self.makeBoardHandler(counter: counter, step: 1000))

        let s1 = FakeSocket()
        let supply = SocketSupply([s1])
        let streamGate = SleepGate()
        let boardGate = BoardSleepGate()
        let defaults = UserDefaults(suiteName: "CliBoardDebounce-\(UUID().uuidString)")!
        let model = CliAgentsModel(
            client: { core.client() },
            defaults: defaults,
            streamFactory: { _ in
                CliAgentStream(
                    requestProvider: { URLRequest(url: URL(string: "wss://core.test/api/cli-agents/stream")!) },
                    makeSocket: { supply.next($0) },
                    sleep: { try await streamGate.sleep($0) },
                    random: { 0 }
                )
            }
        )
        model.boardDebounceDuration = .milliseconds(500)
        model.boardPollInterval = .seconds(15)
        model.boardSleep = { try await boardGate.sleep($0) }

        model.start()
        await eventually { model.connected }

        // While hidden, `.attention` and `.team` must not fetch `/api/cli-agents/board`.
        s1.push(["type": "attention", "needsYou": 0, "unread": 0, "sessions": []])
        s1.push(["type": "team", "runs": []])
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 0)
        XCTAssertNil(model.board)

        // Becoming visible fetches immediately once and parks on the 15s poll timer.
        model.boardVisible = true
        await eventually { model.board?.at == 1000 }
        await eventually { boardGate.activeCount(for: .seconds(15)) == 1 }
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 1)

        // Unrelated `.attention` pushes (no dispatch changes) must not schedule a board refresh.
        s1.push(["type": "attention", "needsYou": 0, "unread": 1, "sessions": [
            ["key": "d1:claude:other", "phase": "done", "rank": 20, "counted": false, "since": 5],
        ]])
        await eventually { model.attention?.unread == 1 }
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(boardGate.activeCount(for: .milliseconds(500)), 0)
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 1)

        // Rapid burst of `.attention` and `.team` messages collapses into a single 0.5s debounced fetch.
        s1.push(["type": "attention", "needsYou": 1, "unread": 0, "sessions": [
            ["key": "d1:claude:s1", "phase": "dispatched", "rank": 31, "counted": false, "since": 10],
        ]])
        await eventually { boardGate.activeCount(for: .milliseconds(500)) == 1 }
        s1.push(["type": "team", "runs": []])
        s1.push(["type": "attention", "needsYou": 0, "unread": 1, "sessions": [
            ["key": "d1:claude:s1", "phase": "done", "rank": 20, "counted": false, "since": 20],
        ]])
        await eventually { model.attention?.unread == 1 && boardGate.activeCount(for: .milliseconds(500)) == 1 }
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 1, "no request before debounce fires")

        let releasedDebounce = boardGate.release(duration: .milliseconds(500))
        XCTAssertTrue(releasedDebounce)
        await eventually { model.board?.at == 2000 }
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 2, "burst collapsed into one debounced fetch")

        // Periodic 15s poll triggers one more refresh.
        let releasedPoll = boardGate.release(duration: .seconds(15))
        XCTAssertTrue(releasedPoll)
        await eventually { model.board?.at == 3000 }
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 3)

        // Disappearing cancels pending timers and ignores subsequent pushes.
        model.boardVisible = false
        await eventually { boardGate.activeCount(for: .seconds(15)) == 0 }
        s1.push(["type": "attention", "needsYou": 0, "unread": 0, "sessions": []])
        s1.push(["type": "team", "runs": []])
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 3)

        boardGate.releaseAll()
        model.stop()
    }

    @MainActor
    func testModelClearsBoardOnDisconnectReconnectAndAccountSwitch() async {
        let core = StubCore()
        let counter = AtomicCounter(100)
        core.handle(Self.makeBoardHandler(counter: counter, step: 100))

        let s1 = FakeSocket(), s2 = FakeSocket(), s3 = FakeSocket(), s4 = FakeSocket()
        let supply = SocketSupply([s1, s2, s3, s4])
        let streamGate = SleepGate()
        let boardGate = BoardSleepGate()
        @MainActor final class ScopeBox { var value: String? = "acct-1" }
        let scopeBox = ScopeBox()
        let defaults = UserDefaults(suiteName: "CliBoardLifecycle-\(UUID().uuidString)")!
        let model = CliAgentsModel(
            client: { core.client() },
            defaults: defaults,
            streamFactory: { _ in
                CliAgentStream(
                    requestProvider: { URLRequest(url: URL(string: "wss://core.test/api/cli-agents/stream")!) },
                    makeSocket: { supply.next($0) },
                    sleep: { try await streamGate.sleep($0) },
                    random: { 0 }
                )
            },
            cacheScope: { scopeBox.value }
        )
        model.boardSleep = { try await boardGate.sleep($0) }
        var unauthorizedCount = 0
        model.onUnauthorized = { unauthorizedCount += 1 }

        model.start()
        await eventually { model.connected }

        model.boardVisible = true
        await eventually { model.board?.at == 100 }

        // Transient disconnect preserves visible board while pausing background polling.
        s1.finish(code: 1001)
        await eventually { model.link == .reconnecting }
        XCTAssertEqual(model.board?.at, 100)
        XCTAssertNil(model.boardError)

        // Reconnect while still visible automatically refreshes the board.
        await streamGate.releaseReconnect()
        await eventually { model.connected && supply.count >= 2 && model.board?.at == 200 }

        // Forced reconnect preserves visible board until the fresh post-reconnect read lands.
        model.reconnect(force: true)
        XCTAssertEqual(model.board?.at, 200)
        await eventually { model.connected && supply.count >= 3 && model.board?.at == 300 }

        // Account switch clears board immediately and reloads for the new account.
        scopeBox.value = "acct-2"
        model.invalidateCachedTranscripts(waitForScope: false)
        XCTAssertNil(model.board)
        XCTAssertNil(model.boardError)
        await eventually { model.connected && supply.count >= 4 && model.board?.at == 400 }

        // 4401 Unauthorized clears board immediately and notifies the auth handler.
        s4.finish(code: CliAgentStream.unauthorizedCode)
        await eventually { model.link == .closed(code: CliAgentStream.unauthorizedCode) }
        XCTAssertNil(model.board)
        XCTAssertNil(model.boardError)
        XCTAssertEqual(unauthorizedCount, 1)

        boardGate.releaseAll()
        model.stop()
    }

    @MainActor
    func testModelRefreshBoardReportsErrorAndClearsOnRetry() async {
        let core = StubCore()
        core.handle(Self.makeBoardResponseHandler { .json(["error": "service unavailable"], status: 503) })
        let defaults = UserDefaults(suiteName: "CliBoardError-\(UUID().uuidString)")!
        let model = CliAgentsModel(client: { core.client() }, defaults: defaults)

        await model.refreshBoard()
        XCTAssertNil(model.board)
        XCTAssertNotNil(model.boardError)

        core.handle(Self.makeBoardResponseHandler { .json(["at": 999, "dispatches": [], "runs": []]) })
        await model.refreshBoard()
        XCTAssertEqual(model.board?.at, 999)
        XCTAssertNil(model.boardError)
    }

    func testDecodeWaitingItemsDropsMalformedAndCapsAtMax() throws {
        var waitingRows: [Any] = [
            NSNull(),
            ["id": "", "sessionKey": "d1:claude:s1", "kind": "request", "text": "x", "since": 1],
            ["id": "bad-key", "sessionKey": "bad", "kind": "request", "text": "x", "since": 1],
            ["id": "bad-kind", "sessionKey": "d1:claude:s1", "kind": "unknown", "text": "x", "since": 1],
            [
                "id": "request:r1",
                "sessionKey": "d1:claude:s1",
                "sessionTitle": "发布脚本",
                "kind": "request",
                "text": "Bash：git push",
                "since": 2000,
                "requestId": "r1",
                "requestKind": "permission",
                "tool": "Bash",
            ],
            [
                "id": "request:q1",
                "sessionKey": "d1:claude:s2",
                "sessionTitle": "部署会话",
                "kind": "request",
                "text": "选择环境？",
                "since": 1900,
                "requestId": "q1",
                "requestKind": "question",
                "question": "选择环境？",
                "options": ["灰度", "生产"],
                "singleChoice": true,
            ],
            [
                "id": "decide:d1",
                "sessionKey": "d1:claude:s3",
                "sessionTitle": "派活会话",
                "kind": "decide",
                "text": "是否保留旧路由？",
                "since": 1800,
                "dispatchId": "d1",
            ],
            [
                "id": "error:d1:claude:s4",
                "sessionKey": "d1:claude:s4",
                "sessionTitle": "出错会话",
                "kind": "error",
                "text": "rate limit",
                "since": 1700,
            ],
        ]
        for idx in 0..<(CliBoard.maxWaiting + 5) {
            waitingRows.append([
                "id": "error:d1:claude:extra-\(idx)",
                "sessionKey": "d1:claude:extra-\(idx)",
                "kind": "error",
                "text": "err \(idx)",
                "since": 1000 - idx,
            ])
        }

        let board = try decodeBoard(["at": 3000, "dispatches": [], "runs": [], "waiting": waitingRows])
        XCTAssertEqual(board.waiting.count, CliBoard.maxWaiting)
        XCTAssertEqual(board.waiting[0].id, "request:r1")
        XCTAssertTrue(board.waiting[0].isPermissionRequest)
        XCTAssertEqual(board.waiting[0].kindLabel, "待审批")
        XCTAssertTrue(board.waiting[1].isSingleChoiceQuestion)
        XCTAssertEqual(board.waiting[1].options, ["灰度", "生产"])
        XCTAssertEqual(board.waiting[2].kind, .decide)
        XCTAssertEqual(board.waiting[3].kind, .error)

        let legacy = try decodeBoard(["at": 3000, "dispatches": [], "runs": []])
        XCTAssertTrue(legacy.waiting.isEmpty)
    }

    func testWaitingSnoozeHidesOneHourReappearsOnChangeAndIsolatesByScope() {
        let suite = "CliBoardSnooze-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }

        let now = 5_000_000
        let item = CliBoardWaitingItem(
            id: "request:r1",
            sessionKey: "d1:claude:s1",
            sessionTitle: "会话1",
            kind: .request,
            text: "Bash：npm test",
            since: now - 5_000,
            requestId: "r1",
            requestKind: .permission,
            tool: "Bash"
        )
        let legacy = [item.id: CliBoardWaitingSnooze.Entry(until: now + 1_000, sig: item.text)]
        let storageKey = CliBoardWaitingSnooze.storageKey(scope: "core-a")
        defaults.set(try? JSONEncoder().encode(legacy), forKey: storageKey)
        XCTAssertTrue(CliBoardWaitingSnooze.load(from: defaults, scope: "core-a", now: now).isEmpty)
        XCTAssertNil(defaults.object(forKey: storageKey))
        let snoozed = CliBoardWaitingSnooze.snooze(item, in: [:], now: now)
        XCTAssertEqual(snoozed[item.id]?.sig.count, 64)
        XCTAssertFalse(CliBoardWaitingSnooze.signature(for: item).contains(item.text))
        CliBoardWaitingSnooze.save(snoozed, to: defaults, scope: "core-a", now: now)

        let loadedA = CliBoardWaitingSnooze.load(from: defaults, scope: "core-a", now: now + 1_000)
        XCTAssertTrue(CliBoardWaitingSnooze.isSnoozed(item, in: loadedA, now: now + 1_000))
        XCTAssertTrue(CliBoardWaitingSnooze.visible([item], snoozed: loadedA, now: now + CliBoardWaitingSnooze.durationMs - 1).isEmpty)

        // Account scope isolation
        let loadedB = CliBoardWaitingSnooze.load(from: defaults, scope: "core-b", now: now + 1_000)
        XCTAssertEqual(CliBoardWaitingSnooze.visible([item], snoozed: loadedB, now: now + 1_000), [item])

        // Reappears when content or requestId changes
        var changedText = item
        changedText.text = "Bash：npm run deploy"
        XCTAssertFalse(CliBoardWaitingSnooze.isSnoozed(changedText, in: loadedA, now: now + 1_000))

        // Reappears once 1 hour elapses
        let expiredA = CliBoardWaitingSnooze.load(from: defaults, scope: "core-a", now: now + CliBoardWaitingSnooze.durationMs)
        XCTAssertEqual(CliBoardWaitingSnooze.visible([item], snoozed: expiredA, now: now + CliBoardWaitingSnooze.durationMs), [item])
    }

    @MainActor
    func testModelRefreshesBoardOnRequestsPushAndAnswersBoardRequest() async throws {
        let core = StubCore()
        let counter = AtomicCounter(0)
        core.handle(Self.makeBoardAnswerHandler(counter: counter, step: 1000))

        let s1 = FakeSocket()
        let supply = SocketSupply([s1])
        let streamGate = SleepGate()
        let boardGate = BoardSleepGate()
        let defaults = UserDefaults(suiteName: "CliBoardRequests-\(UUID().uuidString)")!
        let model = CliAgentsModel(
            client: { core.client() },
            defaults: defaults,
            streamFactory: { _ in
                CliAgentStream(
                    requestProvider: { URLRequest(url: URL(string: "wss://core.test/api/cli-agents/stream")!) },
                    makeSocket: { supply.next($0) },
                    sleep: { try await streamGate.sleep($0) },
                    random: { 0 }
                )
            }
        )
        model.boardDebounceDuration = .milliseconds(500)
        model.boardPollInterval = .seconds(15)
        model.boardSleep = { try await boardGate.sleep($0) }

        model.start()
        await eventually { model.connected }
        model.boardVisible = true
        await eventually { model.board?.at == 1000 }
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 1)

        // New request push triggers debounced board refresh
        s1.push([
            "type": "requests",
            "key": "d1:claude:s1",
            "requests": [[
                "id": "r1",
                "key": "d1:claude:s1",
                "kind": "permission",
                "tool": "Bash",
                "summary": "ls",
                "createdAt": 100,
                "expiresAt": Int(Date().timeIntervalSince1970 * 1000) + 60_000,
            ]],
        ])
        await eventually { boardGate.activeCount(for: .milliseconds(500)) == 1 }
        XCTAssertTrue(boardGate.release(duration: .milliseconds(500)))
        await eventually { model.board?.at == 2000 }

        // Answering directly from the board calls /api/cli-agents/answer and refreshes the board
        try await model.answerBoardRequest(sessionKey: "d1:claude:s1", requestId: "r1", decision: .allow)
        XCTAssertEqual(core.recorded("/api/cli-agents/answer").count, 1)
        XCTAssertEqual(core.recorded("/api/cli-agents/board").count, 3)

        boardGate.releaseAll()
        model.stop()
    }
}
