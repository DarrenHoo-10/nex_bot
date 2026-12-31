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

    func testReusedSessionHasOneCurrentOwnerAndIndependentRunReports() throws {
        let lead = "d1:claude:lead", key = "d1:codex:thread"
        let first = CliTeamWorkerView(id: "w", runId: "old", name: "codex-1", engine: .codex, sessionKey: key,
                                      title: "检查缓存", status: .reported, summary: "旧轮交付")
        let next = CliTeamWorkerView(id: "w", runId: "new", name: "codex-1", engine: .codex, sessionKey: key,
                                     title: "修复刷新", status: .running)
        let old = CliTeamRunView(id: "old", leadKey: lead, status: .finished, workers: [first, first], finishedAt: 900)
        let live = CliTeamRunView(id: "new", leadKey: lead, status: .paused, workers: [next, first, next], updatedAt: 100)
        for runs in [[old, live], [live, old, old]] {
            let index = CliTeamIndex.build(runs)
            XCTAssertEqual(index.workerKeysByLead[lead], [key])
            XCTAssertEqual(index.workerBySession[key]?.worker.title, "修复刷新")
            XCTAssertEqual(index.activeRunByLead[lead]?.workers, [next])
            XCTAssertEqual(index.historyByLead[lead]?.map(\.id), ["old"])
            let history = try XCTUnwrap(index.historyByLead[lead]?.first)
            XCTAssertEqual(history.workers, [first])
            XCTAssertTrue(history.matchesHistory("缓存 旧轮交付"))
            XCTAssertFalse(history.matchesHistory("修复刷新"))
        }

        var closed = live
        closed.status = .finished
        closed.finishedAt = 1000
        closed.workers = [next]
        closed.workers[0].status = .reported
        closed.workers[0].summary = "新轮交付"
        let index = CliTeamIndex.build([old, live, closed])
        XCTAssertNil(index.activeRunByLead[lead])
        XCTAssertEqual(index.workerKeysByLead[lead], [key])
        XCTAssertEqual(index.workerBySession[key]?.isActiveRun, false)
        XCTAssertEqual(index.historyByLead[lead]?.map(\.id), ["new", "old"])
        XCTAssertEqual(index.historyByLead[lead]?.compactMap { $0.workers.first?.summary }, ["新轮交付", "旧轮交付"])
    }

    func testHistoryOnlyIncludesNonemptyRunsAndUnboundDeliveries() throws {
        let lead = "d1:claude:lead"
        let unused = try worker(#","unused":true"#)
        let empty = CliTeamRunView(id: "r1", leadKey: lead, status: .finished, summary: "  ", workers: [unused])
        XCTAssertNil(CliTeamIndex.build([empty]).historyByLead[lead])

        var delivered = try worker(#","stats":{"tokens":42},"pendingRequest":{"id":"q","kind":"question","tool":"Prompt","summary":"新轮提问"},"summary":"原始交付""#)
        delivered.status = .waiting
        let run = CliTeamRunView(id: "r1", leadKey: lead, status: .cancelled, workers: [delivered], finishedAt: 40)
        let summary = CliTeamRunView(id: "r2", leadKey: lead, status: .finished, summary: "总结", finishedAt: 30)
        let index = CliTeamIndex.build([summary, run])
        XCTAssertTrue(index.workerBySession.isEmpty)
        XCTAssertEqual(index.historyByLead[lead]?.count, 2)
        let snapshot = try XCTUnwrap(index.historyByLead[lead]?.first?.workers.first)
        XCTAssertEqual(snapshot.summary, "原始交付")
        XCTAssertNil(snapshot.pendingRequest)
        XCTAssertNil(snapshot.stats)
        XCTAssertFalse(snapshot.status.isLive)
        XCTAssertEqual(index.historyByLead[lead]?.filter { $0.matchesHistory("总结") }.map(\.id), ["r2"])
    }

    func testHistoryFollowsNestedBranchesAndFoldsEvenWithoutChildren() {
        let lead = "d1:claude:lead", child = "d1:codex:branch"
        let index = CliTeamIndex.build([
            CliTeamRunView(id: "r1", leadKey: lead, status: .finished, summary: "父会话交付"),
            CliTeamRunView(id: "r2", leadKey: child, status: .finished, summary: "分支交付")
        ])
        let outline = CliSessionOutline.rows(ranked: [child, lead], eligible: [lead, child],
                                             parent: { $0 == child ? lead : nil }, closed: { _ in false })
        XCTAssertEqual(outline.map(\.childCount), [1, 0])
        let open = index.historyFooters(in: outline, closed: { _ in false })
        XCTAssertNil(open[lead])
        XCTAssertEqual(open[child]?.map(\.id), [child, lead])
        let foldedChild = index.historyFooters(in: outline, closed: { $0 == child })
        XCTAssertEqual(foldedChild[child]?.map(\.id), [lead])
        let folded = CliSessionOutline.rows(ranked: [child], eligible: [lead, child],
                                            parent: { $0 == child ? lead : nil }, closed: { $0 == lead })
        XCTAssertEqual(folded.map(\.id), [lead])
        XCTAssertTrue(index.historyFooters(in: folded, closed: { $0 == lead }).isEmpty)
    }

    func testHistoricalLeadCannotClaimReassignedNativeWorker() {
        let key = "d1:codex:thread"
        let old = CliTeamRunView(id: "old", leadKey: "d1:claude:old", status: .finished, workers: [
            CliTeamWorkerView(id: "w1", runId: "old", name: "codex-1", engine: .codex, sessionKey: key)
        ])
        let live = CliTeamRunView(id: "new", leadKey: "d1:claude:new", workers: [
            CliTeamWorkerView(id: "w2", runId: "new", name: "codex-2", engine: .codex, sessionKey: key, status: .running)
        ])
        let index = CliTeamIndex.build([old, live])
        XCTAssertEqual(index.workerBySession[key]?.run.leadKey, live.leadKey)
        XCTAssertEqual(index.workerKeysByLead[live.leadKey], [key])
        XCTAssertNil(index.workerKeysByLead[old.leadKey])
        XCTAssertEqual(index.historyByLead[old.leadKey]?.first?.workers.first?.id, "w1")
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

    func testCrossDeviceDirectoryPartitionHostsWorkersUnderVisibleLeadAndProtectsFolderMetadata() throws {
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
        let tree = CliSessionDirectory(sessions: [lead, localWorker, remoteWorker], teams: index)
        XCTAssertEqual(tree.groups.first { $0.id == "d1" }?.count, 1)
        XCTAssertEqual(tree.groups.first { $0.id == "d2" }?.count, 0)
        XCTAssertEqual(tree.groups.first { $0.id == "d2" }?.folders, [])
        let folders = tree.groups.first { $0.id == "d1" }?.folders ?? []
        XCTAssertEqual(folders.map(\.label), ["alpha"])
        XCTAssertEqual(folders.first?.cwd, "/work/alpha")
        XCTAssertEqual(folders.first?.roots, ["/work/alpha"])
        XCTAssertEqual(Set(folders.first?.sessions.map(\.key) ?? []), Set([lead.key, localWorker.key, remoteWorker.key]))

        // Batch project hide on d1 touches only d1 sessions, never the hosted d2 worker.
        let hideKeys = CliSessions.projectHideKeys(
            in: try XCTUnwrap(folders.first),
            deviceId: "d1",
            hidden: true,
            isArchived: CliSessions.isArchived
        )
        XCTAssertEqual(Set(hideKeys), Set([lead.key, localWorker.key]))
        XCTAssertFalse(hideKeys.contains(remoteWorker.key))
    }

    func testNestedWorkerAndForkFollowRootDeviceAndProjectDuringSearchAndAttention() throws {
        let lead = cliSession("win:claude:lead", device: "win", cwd: "/w/alpha")
        let mac = cliSession("mac:claude:local", device: "mac", cwd: "/w/local")
        let worker = cliSession("mac:claude:worker", device: "mac", cwd: "/w/beta")
        var fork = cliSession("mac:claude:fork", device: "mac", cwd: "/tmp/gamma")
        fork.forkOf = "worker"
        let leaf = cliSession("mac:claude:leaf", device: "mac", cwd: "/tmp/delta", state: .waiting)
        let team = CliTeamIndex.build([CliTeamRunView(id: "run", leadKey: lead.key, workers: [
            CliTeamWorkerView(id: "w", runId: "run", name: "worker", engine: .claude, sessionKey: worker.key, status: .running)
        ])])
        let tree = CliSessionDirectory(sessions: [leaf, mac, fork, worker, lead, leaf], meta: [
            worker.key: CliWorkbenchMeta(id: "w", version: 1, title: "", parent: mac.key, kind: .worker),
            leaf.key: CliWorkbenchMeta(id: "other", version: 1, title: "", parent: fork.key)
        ], teams: team)
        let win = try XCTUnwrap(tree.groups.first { $0.id == "win" })
        let local = try XCTUnwrap(tree.groups.first { $0.id == "mac" })
        XCTAssertEqual(local.folders.flatMap(\.sessions), [mac])
        XCTAssertEqual(win.folders.map(\.label), ["alpha"])
        XCTAssertEqual(win.folders.first?.roots, [lead.cwd])
        XCTAssertEqual(win.folders.flatMap(\.sessions).first { $0.key == leaf.key }, leaf)
        let all = tree.groups.flatMap(\.folders).flatMap(\.sessions)
        for rows in [all, win.folders.flatMap(\.sessions)] {
            let outline = CliSessionOutline.rows(ranked: [leaf.key], eligible: Set(rows.map(\.key)),
                                                 parent: { tree.parentByKey[$0] }, closed: { _ in false })
            XCTAssertEqual(outline.map(\.id), [lead.key, worker.key, fork.key, leaf.key])
            XCTAssertEqual(outline.map(\.depth), [0, 1, 2, 3])
            XCTAssertTrue(outline.allSatisfy { $0.rootKey == lead.key })
            XCTAssertEqual(CliAttention.stepSession(visibleKeys: outline.map(\.id), selectedKey: lead.key, delta: 1), worker.key)
        }
        let folded = CliSessionOutline.rows(ranked: [leaf.key], eligible: Set(all.map(\.key)),
                                            parent: { tree.parentByKey[$0] }, closed: { $0 == worker.key })
        XCTAssertEqual(folded.map(\.id), [lead.key, worker.key])
        XCTAssertEqual(folded.last?.childCount, 1)
        let held = CliAttention.orderActive([], attention: CliAttentionSnapshot(sessions: [], needsYou: 0, unread: 0),
                                            selectedKey: leaf.key, pin: CliAttentionPin(key: leaf.key, index: 0),
                                            allSessions: [mac.key: mac])
        XCTAssertTrue(held.sessions.isEmpty)
        XCTAssertNil(held.nextPin)
    }

    func testInvalidParentsAndTheirDescendantsStayOutOfDirectoryAndArchive() {
        let rows = ["root", "worker", "fork", "missing", "unresolved", "cycleA", "cycleB", "nested", "self", "deleted", "side", "child"]
            .map { cliSession($0, state: .waiting) }
        func meta(_ parent: String? = nil, kind: CliWorkbenchKind = .main) -> CliWorkbenchMeta {
            CliWorkbenchMeta(id: "test", version: 1, title: "", parent: parent, kind: kind)
        }
        let metadata: [String: CliWorkbenchMeta] = [
            "worker": meta(kind: .worker), "fork": meta(kind: .fork), "missing": meta("gone"),
            "unresolved": CliWorkbenchMeta(id: "x", version: 1, title: "", parentId: "not-loaded"),
            "cycleA": meta("cycleB"), "cycleB": meta("cycleA"), "nested": meta("cycleB"),
            "self": meta("self"), "side": meta("root", kind: .side), "child": meta("deleted")
        ]
        for archived in [false, true] {
            let sessions = rows.map { session in
                var copy = session
                copy.archived = archived
                return copy
            }
            let tree = CliSessionDirectory(sessions: sessions, meta: metadata, deleted: ["deleted"], archived: archived)
            XCTAssertEqual(tree.groups.flatMap(\.folders).flatMap(\.sessions).map(\.key), ["root"])
            XCTAssertTrue(tree.attentionOnly.isEmpty)
            XCTAssertEqual(tree.archivedCount(for: nil), archived ? 1 : 0)
        }
    }

    func testFailedWorkerCanOnlyReceiveAttentionUnderItsEligibleLead() {
        let lead = cliSession("win:claude:lead", device: "win")
        let worker = cliSession("mac:claude:worker", device: "mac", state: .waiting)
        var child = cliSession("mac:claude:fork", device: "mac")
        child.forkOf = "worker"
        let teams = CliTeamIndex.build([CliTeamRunView(id: "run", leadKey: lead.key, workers: [
            CliTeamWorkerView(id: "w", runId: "run", name: "worker", engine: .claude,
                              sessionKey: worker.key, status: .failed)
        ])])
        let tree = CliSessionDirectory(sessions: [worker, child, lead], teams: teams)
        XCTAssertEqual(tree.groups.flatMap(\.folders).flatMap(\.sessions), [lead])
        XCTAssertEqual(tree.attentionOnly, [worker])
        XCTAssertEqual(tree.parentByKey[worker.key], lead.key)
        XCTAssertNil(tree.rootByKey[child.key])
        let deleted = CliSessionDirectory(sessions: [worker, lead], teams: teams, deleted: [lead.key])
        XCTAssertTrue(deleted.attentionOnly.isEmpty)
        XCTAssertTrue(deleted.groups.flatMap(\.folders).isEmpty)
    }

    func testSelfAssignedRunCannotCreateARootFromMissingMetadata() {
        let worker = cliSession("mac:claude:w", device: "mac")
        let teams = CliTeamIndex.build([CliTeamRunView(id: "run", leadKey: worker.key, workers: [
            CliTeamWorkerView(id: "w", runId: "run", name: "worker", engine: .claude, sessionKey: worker.key)
        ])])
        let tree = CliSessionDirectory(sessions: [worker], teams: teams)
        XCTAssertTrue(tree.groups.flatMap(\.folders).isEmpty)
        XCTAssertTrue(tree.rootByKey.isEmpty)
    }

    func testArchivedParentAndWorkerMustShareTheSameVisibleScope() {
        var lead = cliSession("win:claude:lead", device: "win", hidden: true)
        var worker = cliSession("mac:claude:child", device: "mac", state: .waiting)
        let meta = [worker.key: CliWorkbenchMeta(id: "w", version: 1, title: "", parent: lead.key, kind: .worker)]
        let hidden = CliSessionDirectory(sessions: [worker, lead], meta: meta)
        XCTAssertTrue(hidden.groups.flatMap(\.folders).isEmpty)
        XCTAssertNil(hidden.rootByKey[worker.key])
        worker.archived = true
        let archive = CliSessionDirectory(sessions: [worker, lead], meta: meta, archived: true)
        XCTAssertEqual(archive.archivedCount(for: "win"), 1)
        XCTAssertEqual(archive.archivedCount(for: "mac"), 0)
        XCTAssertEqual(archive.rootByKey[worker.key], lead.key)
        XCTAssertTrue(archive.groups.first { $0.id == "mac" }?.folders.isEmpty == true)
        lead.hidden = false
        let missing = CliSessionDirectory(sessions: [worker, lead], meta: meta, archived: true)
        XCTAssertTrue(missing.groups.flatMap(\.folders).isEmpty)
    }

    func testHistoryUsesOriginalLeadEvenWhenWorkerMustRemainInteractive() {
        let lead = cliSession("win:claude:lead", device: "win")
        let worker = cliSession("mac:claude:child", device: "mac")
        let teams = CliTeamIndex.build([CliTeamRunView(id: "closed", leadKey: lead.key, status: .finished, workers: [
            CliTeamWorkerView(id: "w", runId: "closed", name: "report", engine: .claude,
                              sessionKey: worker.key, status: .reported, summary: "result")
        ])])
        let tree = CliSessionDirectory(sessions: [worker, lead], teams: teams)
        let sessions = tree.groups.flatMap(\.folders).flatMap(\.sessions)
        let ordinary = teams.nativeDirectoryRows(sessions, parents: tree.parentByKey, query: "result", keepSession: { _ in false })
        XCTAssertEqual(ordinary.map(\.key), [lead.key])
        XCTAssertEqual(teams.historyByLead[lead.key]?.first?.id, "closed")
        let kept = teams.nativeDirectoryRows(sessions, parents: tree.parentByKey, query: "", keepSession: { $0 == worker.key })
        let outline = CliSessionOutline.rows(ranked: [worker.key], eligible: Set(kept.map(\.key)),
                                             parent: { tree.parentByKey[$0] }, closed: { _ in false })
        XCTAssertEqual(outline.map(\.id), [lead.key, worker.key])
        XCTAssertEqual(outline.map(\.depth), [0, 1])
        let missing = CliSessionDirectory(sessions: [worker], teams: teams)
        XCTAssertTrue(missing.groups.flatMap(\.folders).isEmpty)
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
