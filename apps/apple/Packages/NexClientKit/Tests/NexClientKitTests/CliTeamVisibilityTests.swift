import XCTest
@testable import NexClientKit

// Collaboration workers that ended without ever being used are hidden, as on Web.

final class CliTeamVisibilityTests: XCTestCase {
    func testTeamWorkerLimit() throws {
        XCTAssertEqual(CliTeamSettings(maxWorkers: 20).maxWorkers, 20)
        XCTAssertEqual(CliTeamSettings(maxWorkers: 21).maxWorkers, 20)
        for value in [1, 10, 15, 20, 21] {
            let json = #"{"maxWorkers":\#(value)}"#
            let settings = try JSONDecoder().decode(CliTeamSettings.self, from: Data(json.utf8))
            XCTAssertEqual(settings.maxWorkers, min(20, value))
        }
    }

    private func worker(_ extra: String) throws -> CliTeamWorkerView {
        let json = #"{"id":"w1","runId":"r1","name":"agy-1","engine":"agy","status":"stopped""# + extra + "}"
        return try JSONDecoder().decode(CliTeamWorkerView.self, from: Data(json.utf8))
    }

    func testPendingRequestIsOptionalAndDecodesTerminalTrust() throws {
        XCTAssertNil(try worker("").pendingRequest)
        let current = try worker(#","pendingRequest":{"id":"q1","kind":"question","tool":"TerminalPrompt","summary":"Trust?","trust":true}"#)
        XCTAssertEqual(current.pendingRequest?.kind, .question)
        XCTAssertEqual(current.pendingRequest?.trust, true)
        let permission = try worker(#","pendingRequest":{"id":"p1","kind":"permission","tool":"Bash","summary":"读取项目文件"}"#)
        XCTAssertEqual(permission.pendingRequest?.summary, "读取项目文件")
        XCTAssertNil(permission.pendingRequest?.trust)
    }

    func testOptionalWorkerStats() throws {
        XCTAssertNil(try worker("").stats)
        let current = try worker(#","stats":{"elapsedMs":720000,"tokens":38000,"changes":{"files":5,"added":120,"removed":30}}"#)
        XCTAssertEqual(current.stats?.summary, "用时 12 分 · 38K token · 未提交 5 文件 +120/-30")
        XCTAssertEqual(try worker(#","stats":{"elapsedMs":12500}"#).stats?.summary, "用时 12 秒")
        XCTAssertNil(try worker(#","stats":{"tokens":"bad"}"#).stats)
    }

    func testUnusedStoppedWorkerIsHidden() throws {
        let unused = try worker(#","unused":true"#)
        XCTAssertTrue(unused.unused)
        XCTAssertFalse(unused.isVisible)
    }

    func testStoppedWorkerThatWorkedStaysVisible() throws {
        let worked = try worker("")
        XCTAssertFalse(worked.unused)
        XCTAssertTrue(worked.isVisible)
    }

    func testFailedWorkerStaysHidden() throws {
        let json = #"{"id":"w2","runId":"r1","name":"codex-1","engine":"codex","status":"failed"}"#
        let failed = try JSONDecoder().decode(CliTeamWorkerView.self, from: Data(json.utf8))
        XCTAssertFalse(failed.isVisible)
    }

    func testDispatchCardParsesSummaryFieldsAndPointerBody() throws {
        let raw = """
        <!-- nexagent-team:{"kind":"task","heading":"主会话 → agy-1","subtitle":"跟进要求 · 修复发送草稿","role":"前端","summary":"保留失败草稿并支持重试"} -->
        [NexAgent] The lead assigned you a task. Run `nex task` to read the instructions.
        """
        let card = try XCTUnwrap(CliTeamCard.parse(raw))
        XCTAssertEqual(card.kind, .task)
        XCTAssertEqual(card.assignee, "agy-1")
        XCTAssertEqual(card.taskTitle, "修复发送草稿")
        XCTAssertEqual(card.goal, "修复发送草稿")
        XCTAssertEqual(card.brief, "保留失败草稿并支持重试")
        XCTAssertNil(card.body)
    }

    func testEscalationCardParsesWorkerBlockerAndNeedsAlias() throws {
        let raw = """
        <!-- nexagent-team:{"kind":"escalation","heading":"codex-1 · 异常升级","subtitle":"阻塞升级 · 部署验证","outcome":"failed","blocker":"缺少生产环境密钥","needs":"请提供临时只读 Token"} -->
        详细堆栈日志与排查记录
        """
        let card = try XCTUnwrap(CliTeamCard.parse(raw))
        XCTAssertEqual(card.kind, .escalation)
        XCTAssertEqual(card.workerName, "codex-1")
        XCTAssertEqual(card.taskTitle, "部署验证")
        XCTAssertEqual(card.blocker, "缺少生产环境密钥")
        XCTAssertEqual(card.needsHelp, "请提供临时只读 Token")
        XCTAssertEqual(card.body, "详细堆栈日志与排查记录")
    }

    func testWorkerDecodesOptionalDeviceIdAndResolvesTargetDevice() throws {
        let withBoth = try worker(#","sessionKey":"d2:codex:w1","deviceId":"d3""#)
        XCTAssertEqual(withBoth.deviceId, "d3")
        // sessionKey prefix takes precedence for legacy-Core compatibility.
        XCTAssertEqual(withBoth.resolvedDeviceId, "d2")

        let launchFailed = try worker(#","sessionKey":null,"deviceId":"d2""#)
        XCTAssertNil(launchFailed.sessionKey)
        XCTAssertEqual(launchFailed.deviceId, "d2")
        XCTAssertEqual(launchFailed.resolvedDeviceId, "d2")

        let legacy = try worker("")
        XCTAssertNil(legacy.deviceId)
        XCTAssertNil(legacy.resolvedDeviceId)

        let run = CliTeamRunView(
            id: "r1",
            leadKey: "d1:codex:native-lead",
            title: "跨设备协作",
            status: .active,
            workers: [withBoth, launchFailed, legacy]
        )
        let names: [String: String] = ["d1": "办公室电脑", "d2": "Mac Air"]
        XCTAssertEqual(run.remoteDeviceName(for: withBoth, deviceName: { names[$0] }), "Mac Air")
        XCTAssertEqual(run.remoteDeviceName(for: launchFailed, deviceName: { names[$0] }), "Mac Air")
        XCTAssertEqual(run.remoteDeviceName(for: launchFailed, deviceName: { _ in nil }), "d2")
        XCTAssertNil(run.remoteDeviceName(for: legacy, deviceName: { names[$0] }))

        let sameDevice = try worker(#","sessionKey":"d1:agy:local-1""#)
        XCTAssertNil(run.remoteDeviceName(for: sameDevice, deviceName: { names[$0] }))
    }

    func testCrossDeviceDirectoryPartitionHostsWorkersUnderVisibleLeadAndProtectsFolderMetadata() {
        let lead = cliSession("d1:codex:native-lead", device: "d1", cwd: "/work/alpha", liveIn: .terminal, at: 2000, engine: .codex, title: "原生主会话")
        let localWorker = cliSession("d1:agy:w-local", device: "d1", cwd: "/work/alpha-wt", at: 2100, engine: .agy, title: "本机工人")
        let remoteWorker = cliSession("d2:codex:w-remote", device: "d2", cwd: "/Users/me/beta", at: 2200, engine: .codex, title: "远端工人")
        let run = CliTeamRunView(
            id: "r-xdev",
            leadKey: lead.key,
            title: "跨设备协作",
            status: .active,
            workers: [
                CliTeamWorkerView(id: "w1", runId: "r-xdev", name: "agy-1", engine: .agy, sessionKey: localWorker.key, cwd: localWorker.cwd, status: .running, deviceId: "d1"),
                CliTeamWorkerView(id: "w2", runId: "r-xdev", name: "codex-1", engine: .codex, sessionKey: remoteWorker.key, cwd: remoteWorker.cwd, status: .running, deviceId: "d2"),
            ]
        )
        let index = CliTeamIndex.build([run])
        let isWorker: (CliSession) -> Bool = { index.workerBySession[$0.key] != nil }
        let parentOf: (CliSession) -> CliSessionKey? = { index.workerBySession[$0.key]?.run.leadKey }

        let partitioned = CliSessions.partitionDirectorySessionsByDevice(
            deviceIds: ["d1", "d2"],
            sessions: [lead, localWorker, remoteWorker],
            crossDevice: true,
            isWorker: isWorker,
            parentOf: parentOf
        )
        XCTAssertEqual(partitioned["d1"]?.map(\.key), [lead.key, localWorker.key, remoteWorker.key])
        XCTAssertEqual(partitioned["d2"]?.map(\.key), [])

        // Host folder derives cwd/roots strictly from lead, never from remoteWorker's /Users/me/beta.
        let folders = CliSessions.directoryProjectFolders(
            sessions: partitioned["d1"] ?? [],
            order: [],
            isWorker: isWorker,
            parentOf: parentOf
        )
        XCTAssertEqual(folders.map(\.label), ["alpha"])
        XCTAssertEqual(folders.first?.cwd, "/work/alpha")
        XCTAssertEqual(folders.first?.roots, ["/work/alpha"])
        XCTAssertEqual(Set(folders.first?.sessions.map(\.key) ?? []), Set([lead.key, localWorker.key, remoteWorker.key]))

        // Batch project hide on d1 touches only d1 sessions, never the hosted d2 worker.
        let hideKeys = CliSessions.projectHideKeys(
            in: folders[0],
            deviceId: "d1",
            hidden: true,
            isArchived: CliSessions.isArchived
        )
        XCTAssertEqual(Set(hideKeys), Set([lead.key, localWorker.key]))
        XCTAssertFalse(hideKeys.contains(remoteWorker.key))
    }

    func testCrossDeviceDirectoryPartitionKeepsWorkerOnRealDeviceWhenFilteredOrLeadHiddenAndBreaksCycles() {
        let lead = cliSession("d1:claude:lead", device: "d1", cwd: "/work/alpha", at: 1000)
        let mid = cliSession("d2:codex:mid", device: "d2", cwd: "/work/beta", at: 1100, engine: .codex)
        let leaf = cliSession("d3:agy:leaf", device: "d3", cwd: "/work/gamma", at: 1200, engine: .agy)
        let parents: [CliSessionKey: CliSessionKey] = [mid.key: lead.key, leaf.key: mid.key]

        // Single-device filter (crossDevice: false) keeps every worker on its real device.
        let isolated = CliSessions.partitionDirectorySessionsByDevice(
            deviceIds: ["d1", "d2", "d3"],
            sessions: [lead, mid, leaf],
            crossDevice: false,
            isWorker: { parents[$0.key] != nil },
            parentOf: { parents[$0.key] }
        )
        XCTAssertEqual(isolated["d1"]?.map(\.key), [lead.key])
        XCTAssertEqual(isolated["d2"]?.map(\.key), [mid.key])
        XCTAssertEqual(isolated["d3"]?.map(\.key), [leaf.key])

        // Multi-hop chain hosts all descendants under visible root lead in all-devices view.
        let chain = CliSessions.partitionDirectorySessionsByDevice(
            deviceIds: ["d1", "d2", "d3"],
            sessions: [lead, mid, leaf],
            crossDevice: true,
            isWorker: { parents[$0.key] != nil },
            parentOf: { parents[$0.key] }
        )
        XCTAssertEqual(chain["d1"]?.map(\.key), [lead.key, mid.key, leaf.key])
        XCTAssertEqual(chain["d2"]?.map(\.key), [])
        XCTAssertEqual(chain["d3"]?.map(\.key), [])

        // Invisible lead (omitted from visible sessions) keeps worker on its real device.
        let leadHidden = CliSessions.partitionDirectorySessionsByDevice(
            deviceIds: ["d1", "d2"],
            sessions: [mid],
            crossDevice: true,
            isWorker: { parents[$0.key] != nil },
            parentOf: { parents[$0.key] }
        )
        XCTAssertEqual(leadHidden["d1"]?.map(\.key), [])
        XCTAssertEqual(leadHidden["d2"]?.map(\.key), [mid.key])

        // Cross-device cycle keeps each session on its own device without loss.
        let cycA = cliSession("d1:claude:ca", device: "d1", cwd: "/work/a", at: 1000)
        let cycB = cliSession("d2:codex:cb", device: "d2", cwd: "/work/b", at: 1001, engine: .codex)
        let cycleParents: [CliSessionKey: CliSessionKey] = [cycA.key: cycB.key, cycB.key: cycA.key]
        let cycle = CliSessions.partitionDirectorySessionsByDevice(
            deviceIds: ["d1", "d2"],
            sessions: [cycA, cycB],
            crossDevice: true,
            isWorker: { _ in true },
            parentOf: { cycleParents[$0.key] }
        )
        XCTAssertEqual(cycle["d1"]?.map(\.key), [cycA.key])
        XCTAssertEqual(cycle["d2"]?.map(\.key), [cycB.key])
    }

    func testInlineDispatchCursorPlacesWorkersAboveSettledConclusion() {
        let workers = [
            CliTeamWorkerView(id: "w1", runId: "r1", name: "agy-2", engine: .agy, status: .reported, createdAt: 2000, updatedAt: 2100),
            CliTeamWorkerView(id: "w2", runId: "r1", name: "agy-3", engine: .agy, status: .reported, createdAt: 2500, updatedAt: 2600),
            CliTeamWorkerView(id: "w3", runId: "r1", name: "codex-5", engine: .codex, status: .reported, createdAt: 5020, updatedAt: 5040),
        ]
        let run = CliTeamRunView(id: "r1", leadKey: "d1:codex:lead", title: "协作", status: .finished, workers: workers)
        let timeline = [
            CliItem(id: "u1", ts: 1000, kind: .user, text: "实现 Board", turnId: "t1"),
            CliItem(id: "a1", ts: 5000, kind: .assistant, text: "已完成 Board 第一版实现", turnId: "t1"),
            CliItem(id: "u2", ts: 6000, kind: .user, text: "现在什么情况了？", turnId: "t2"),
        ]
        let conclusionEndCutoffs = ["a1": 5050]

        var cursor = CliTeamDispatchCursor(runs: [run], firstBlockTs: 1000, hasMoreOlder: false)
        var rows: [String] = []
        var currentTurn: String?
        for item in timeline {
            if currentTurn != item.turnId {
                if item.ts > 0 {
                    rows.append(contentsOf: cursor.take(before: item.ts, inclusive: false).map { "dispatch:\($0.name)" })
                }
                currentTurn = item.turnId
            }
            if let cutoff = CliTeamDispatchCursor.cutoff(for: item, conclusionEndCutoff: conclusionEndCutoffs[item.id]) {
                rows.append(contentsOf: cursor.take(before: cutoff.ts, inclusive: cutoff.inclusive).map { "dispatch:\($0.name)" })
            }
            rows.append("\(item.kind.rawValue):\(item.id)")
        }
        rows.append(contentsOf: cursor.take(before: nil, inclusive: true).map { "dispatch:\($0.name)" })

        XCTAssertEqual(rows, [
            "user:u1",
            "dispatch:agy-2",
            "dispatch:agy-3",
            "dispatch:codex-5",
            "assistant:a1",
            "user:u2",
        ])
    }

    func testInlineDispatchCursorKeepsIdleReviewerBetweenTurns() {
        let workers = [
            CliTeamWorkerView(id: "w1", runId: "r1", name: "agy-1", engine: .agy, status: .reported, createdAt: 1200, updatedAt: 1300),
            CliTeamWorkerView(id: "w2", runId: "r1", name: "codex-1", engine: .codex, status: .running, createdAt: 3000, updatedAt: 3100),
        ]
        let run = CliTeamRunView(id: "r1", leadKey: "d1:codex:lead", title: "协作", status: .active, workers: workers)
        let timeline = [
            CliItem(id: "u1", ts: 1000, kind: .user, text: "开工", turnId: "t1"),
            CliItem(id: "a1", ts: 1450, kind: .assistant, text: "已派发 agy-1", turnId: "t1"),
            CliItem(id: "u2", ts: 4500, kind: .user, text: "汇报", turnId: "t2"),
            CliItem(id: "a2", ts: 4950, kind: .assistant, text: "全部完成", turnId: "t2"),
        ]
        let conclusionEndCutoffs = ["a1": 1500, "a2": 5000]

        var cursor = CliTeamDispatchCursor(runs: [run], firstBlockTs: 1000, hasMoreOlder: false)
        var rows: [String] = []
        var currentTurn: String?
        for item in timeline {
            if currentTurn != item.turnId {
                if item.ts > 0 {
                    rows.append(contentsOf: cursor.take(before: item.ts, inclusive: false).map { "dispatch:\($0.name)" })
                }
                currentTurn = item.turnId
            }
            if let cutoff = CliTeamDispatchCursor.cutoff(for: item, conclusionEndCutoff: conclusionEndCutoffs[item.id]) {
                rows.append(contentsOf: cursor.take(before: cutoff.ts, inclusive: cutoff.inclusive).map { "dispatch:\($0.name)" })
            }
            rows.append("\(item.kind.rawValue):\(item.id)")
        }
        rows.append(contentsOf: cursor.take(before: nil, inclusive: true).map { "dispatch:\($0.name)" })

        XCTAssertEqual(rows, [
            "user:u1",
            "dispatch:agy-1",
            "assistant:a1",
            "dispatch:codex-1",
            "user:u2",
            "assistant:a2",
        ])
    }
}
