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

    func testCurrentBindingWinsAcrossRunsInEitherOrderAndHistoryKeepsBothReports() throws {
        let lead = "d1:claude:lead", key = "d1:codex:thread"
        let first = CliTeamWorkerView(id: "w", runId: "first", name: "codex-1", engine: .codex, sessionKey: key,
                                      title: "任务一", status: .reported, summary: "旧场报告")
        let next = CliTeamWorkerView(id: "w", runId: "next", name: "codex-1", engine: .codex, sessionKey: key,
                                     title: "任务二", status: .running, summary: "本场报告")
        let old = CliTeamRunView(id: "first", leadKey: lead, status: .finished, workers: [first], finishedAt: 900)
        let live = CliTeamRunView(id: "next", leadKey: lead, status: .paused, workers: [next], updatedAt: 100)
        for runs in [[old, live], [live, old]] {
            let index = CliTeamIndex.build(runs)
            XCTAssertEqual(index.workerKeysByLead[lead], [key])
            XCTAssertEqual(index.workerBySession[key]?.worker.title, "任务二")
            XCTAssertEqual(index.activeRunByLead[lead]?.visibleWorkers.count, 1)
            XCTAssertEqual(index.historyByLead[lead]?.map(\.id), ["first"])
            XCTAssertEqual(index.workerByID[first.participation]?.worker.summary, "旧场报告")
            XCTAssertEqual(index.workerByID[next.participation]?.worker.summary, "本场报告")
            XCTAssertEqual(index.workerByID[first.participation]?.inPrimaryGroup, false)
            XCTAssertNotEqual(first.participation.dispatchRowID, next.participation.dispatchRowID)
            XCTAssertTrue(try XCTUnwrap(index.historyByLead[lead]?.first).matchesHistory("任务一 旧场报告"))
        }

        var closed = live
        closed.status = .finished
        closed.finishedAt = 1000
        closed.workers[0].status = .reported
        let index = CliTeamIndex.build([closed, old, live])
        XCTAssertNil(index.activeRunByLead[lead])
        XCTAssertEqual(index.workerBySession[key]?.run.id, "next")
        XCTAssertEqual(index.workerBySession[key]?.inPrimaryGroup, false)
        XCTAssertEqual(index.historyByLead[lead]?.map(\.id), ["next", "first"])
        XCTAssertEqual(index.directoryTone(for: cliSession(key, state: .running)), .running)
        let counts = index.activeWorkingWorkers(for: lead, sessionsByKey: [key: cliSession(key, state: .running)], pending: [key: 1])
        XCTAssertEqual(counts.working, 0)
        XCTAssertEqual(counts.waiting, 0)
    }

    func testRekeyedLeadDoesNotClaimCurrentSessionForArchive() {
        let key = "d1:codex:thread"
        let old = CliTeamRunView(id: "old", leadKey: "d1:claude:old", status: .cancelled, workers: [
            CliTeamWorkerView(id: "w1", runId: "old", name: "codex-1", engine: .codex, sessionKey: key)
        ])
        let current = CliTeamRunView(id: "new", leadKey: "d1:claude:new", workers: [
            CliTeamWorkerView(id: "w2", runId: "new", name: "codex-2", engine: .codex, sessionKey: key, status: .running)
        ])
        let index = CliTeamIndex.build([old, current])
        XCTAssertEqual(index.workerBySession[key]?.run.leadKey, current.leadKey)
        XCTAssertEqual(index.workerKeysByLead[current.leadKey], [key])
        XCTAssertTrue(index.workerKeysByLead[old.leadKey, default: []].isEmpty)
        XCTAssertEqual(index.historyByLead[old.leadKey]?.first?.workers.first?.id, "w1")

        var delayed = old
        delayed.status = .active
        delayed.workers[0].status = .running
        var fresh = current
        fresh.updatedAt = 200
        let overlap = CliTeamIndex.build([delayed, fresh])
        XCTAssertEqual(overlap.activeWorkingWorkers(for: old.leadKey, sessionsByKey: [:]).working, 0)
        XCTAssertEqual(overlap.activeWorkingWorkers(for: fresh.leadKey, sessionsByKey: [:]).working, 1)
    }

    func testRosterCountsOnlyCurrentParticipantsAndIgnoresLaterSessionActivity() {
        let lead = "d1:claude:lead"
        func member(_ n: Int, _ runId: String, _ status: CliTeamWorkerStatus) -> CliTeamWorkerView {
            CliTeamWorkerView(id: "w\(n)", runId: runId, name: "codex-\(n)", engine: .codex,
                              sessionKey: "d1:codex:\(n)", status: status)
        }
        let old = CliTeamRunView(id: "r1", leadKey: lead, status: .finished, workers: (1...9).map { member($0, "r1", .reported) })
        var workers = (1...6).map { member($0, "r2", $0 == 1 ? .running : .reported) }
        workers.append(member(1, "r2", .running))
        var stale = member(7, "r2", .stopped)
        stale.sessionKey = workers.first?.sessionKey
        workers.append(stale)
        workers.append(member(8, "r1", .waiting))
        let live = CliTeamRunView(id: "r2", leadKey: lead, workers: workers)
        let index = CliTeamIndex.build([live, old, old])
        XCTAssertEqual(index.historyByLead[lead]?.count, 1)
        XCTAssertEqual(index.activeRunByLead[lead]?.visibleWorkers.count, 6)
        XCTAssertEqual(index.workerKeysByLead[lead]?.count, 9)
        let sessions = ["d1:codex:2": cliSession("d1:codex:2", state: .running)]
        XCTAssertEqual(index.directoryTone(for: cliSession("d1:codex:1", state: .running)), .running)
        XCTAssertEqual(index.directoryTone(for: cliSession("d1:codex:2", state: .running)), .idle)
        XCTAssertEqual(index.directoryTone(for: cliSession("d1:codex:2", state: .waiting)), .waiting)
        let counts = index.activeWorkingWorkers(for: lead, sessionsByKey: sessions, pending: ["d1:codex:9": 1])
        XCTAssertEqual(counts.working, 1)
        XCTAssertEqual(counts.waiting, 0)
        let waiting = index.activeWorkingWorkers(for: lead, sessionsByKey: sessions, pending: ["d1:codex:1": 1])
        XCTAssertEqual(waiting.working, 0)
        XCTAssertEqual(waiting.waiting, 1)
    }

    func testLegacyCardsAndOldRunCannotOpenANewerConversation() throws {
        let lead = "d1:claude:lead", key = "d1:codex:thread"
        let current = CliTeamWorkerView(id: "w", runId: "r2", name: "codex-1", engine: .codex, sessionKey: key, status: .running)
        let run = CliTeamRunView(id: "r2", leadKey: lead, workers: [current])
        let binding = try XCTUnwrap(CliTeamIndex.build([run]).workerBySession[key])
        let raw = #"<!-- nexagent-team:{"kind":"report","heading":"汇报","sourceSessionKey":"d1:codex:thread","brief":"已交付""#
        for suffix in ["", #","runId":"r2""#, #","workerId":"w""#, #","runId":"r1","workerId":"w""#, #","runId":"r2","workerId":"other""#] {
            let card = try XCTUnwrap(CliTeamCard.parse(raw + suffix + "} -->"))
            XCTAssertNil(card.currentSessionKey(in: lead, binding: binding))
            XCTAssertEqual(card.brief, "已交付")
        }
        let report = try XCTUnwrap(CliTeamCard.parse(raw + #","runId":"r2","workerId":"w"} -->"#))
        XCTAssertEqual(report.currentSessionKey(in: lead, binding: binding), key)
        XCTAssertNil(report.currentSessionKey(in: "d1:claude:other", binding: binding))
        XCTAssertEqual(CliTeamCard.dispatch(for: current).currentSessionKey(in: lead, binding: binding), key)
        var closed = run
        closed.status = .finished
        XCTAssertNil(report.currentSessionKey(in: lead, binding: CliTeamIndex.build([closed]).workerBySession[key]))
    }

    func testHistoryKeepsUnboundReportsButDropsLiveTelemetryAndFoldsAfterChildren() throws {
        let lead = "d1:claude:lead", child = "d1:codex:child"
        var stale = try worker(#","stats":{"tokens":42},"pendingRequest":{"id":"q","kind":"question","tool":"Prompt","summary":"新场提问"},"summary":"原始报告""#)
        stale.status = .waiting
        let old = CliTeamRunView(id: "r1", leadKey: lead, status: .finished, workers: [stale])
        let delivered = CliTeamRunView(id: "r2", leadKey: child, status: .finished, summary: "交付")
        let index = CliTeamIndex.build([old, delivered])
        let snapshot = try XCTUnwrap(index.workerByID[stale.participation]?.worker)
        XCTAssertEqual(snapshot.summary, "原始报告")
        XCTAssertNil(snapshot.pendingRequest)
        XCTAssertNil(snapshot.stats)
        XCTAssertFalse(snapshot.status.isLive)
        let outline = CliSessionOutline.rows(ranked: [lead, child], eligible: [lead, child],
                                             parent: { $0 == child ? lead : nil }, closed: { _ in false })
        let footers = index.historyFooters(in: outline)
        XCTAssertNil(footers[lead])
        XCTAssertEqual(footers[child]?.map(\.id), [child, lead])
    }

    @MainActor
    func testRebindingUpdatesAutomaticTitlePreservesRenameAndIgnoresLateOpenRun() {
        let core = StubCore()
        let model = CliAgentsModel(client: { core.client(token: "tok") })
        let lead = "d1:claude:lead", key = "d1:codex:thread"
        let session = cliSession(key, engine: .codex)
        let old = CliTeamRunView(id: "a", leadKey: lead, status: .finished, workers: [
            CliTeamWorkerView(id: "w1", runId: "a", name: "codex-1", engine: .codex, sessionKey: key, title: "上场任务")
        ], updatedAt: 500)
        let next = CliTeamRunView(id: "b", leadKey: lead, workers: [
            CliTeamWorkerView(id: "w2", runId: "b", name: "codex-1", engine: .codex, sessionKey: key, title: "本场任务", status: .running)
        ], updatedAt: 200)
        var meta = CliWorkbenchSession(id: "wb", sessionKey: key, kind: .worker, title: "上场任务")
        model.handle(.message(.workbench([meta])))
        model.handle(.message(.team(runs: [next, old], run: nil)))
        var late = old
        late.status = .active
        model.handle(.message(.team(runs: nil, run: late)))
        XCTAssertEqual(model.workerBinding(for: key)?.worker.id, "w2")
        XCTAssertEqual(model.displayTitle(for: session), "本场任务")
        meta.title = "自定名称"
        meta.version += 1
        model.handle(.message(.workbench([meta])))
        XCTAssertEqual(model.displayTitle(for: session), "自定名称")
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

    func testCachedDispatchesKeepReusedWorkerIDsDistinctAtTheSameTimestamp() throws {
        let lead = "d1:claude:lead", key = "d1:codex:thread"
        let first = CliTeamWorkerView(id: "w", runId: "a", name: "codex-1", engine: .codex, sessionKey: key,
                                      status: .reported, summary: "旧场报告", createdAt: 1000)
        let next = CliTeamWorkerView(id: "w", runId: "b", name: "codex-1", engine: .codex, sessionKey: key,
                                     status: .running, createdAt: 1000)
        let old = CliTeamRunView(id: "a", leadKey: lead, status: .finished, workers: [first])
        let live = CliTeamRunView(id: "b", leadKey: lead, workers: [next])
        let data = try JSONEncoder().encode([live, old, old])
        let runs = try JSONDecoder().decode([CliTeamRunView].self, from: data)
        var cursor = CliTeamDispatchCursor(runs: runs, firstBlockTs: 1000, hasMoreOlder: true)
        XCTAssertTrue(cursor.take(before: 1000).isEmpty)
        let cards = cursor.take(before: 1000, inclusive: true)
        XCTAssertEqual(cards.map(\.participation), [first.participation, next.participation])
        XCTAssertEqual(cards.map(\.status), [.reported, .running])
        XCTAssertEqual(cards.first?.summary, "旧场报告")
        XCTAssertTrue(cursor.take().isEmpty)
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
