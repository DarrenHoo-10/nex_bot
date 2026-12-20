import XCTest
import SwiftUI
import NexClientKit
@testable import NexRenderFixture

/// A fake Core for the Agent views: two computers, live and stopped sessions with context usage, a folder tree.
private final class AgentFixtureProtocol: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        let url = request.url!
        let query = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
        let payload: Any
        switch url.path {
        case "/api/cli-agents":
            let cap: [String: Any] = ["version": 1, "engines": ["claude", "codex", "agy"], "terminal": ["name": "herdr-core", "version": "0.1.21", "ready": true], "features": ["launchOptions", "models", "dirs", "attach", "gitBranch"]]
            func session(_ id: String, _ title: String, _ state: String, _ cwd: String, _ at: Int, context: [String: Any]? = nil, engine: String = "claude", liveIn: String? = nil) -> [String: Any] {
                var s: [String: Any] = ["key": "win:\(engine):\(id)", "deviceId": "win", "hidden": false, "online": true, "engine": engine, "nativeId": id, "configDir": "",
                                        "cwd": cwd, "title": title, "state": state, "lastActivityAt": at, "repoRoot": cwd.components(separatedBy: "/.claude/").first ?? cwd]
                if let context { s["context"] = context }
                if let liveIn { s["liveIn"] = liveIn }
                return s
            }
            payload = ["devices": [["id": "win", "name": "darren-win-1", "online": true, "cliAgents": cap]],
                       "sessions": [session("s1", "NexAgent 模型选择与新建会话", "running", "D:/ProgrammingProjects/nex_bot", 1_800_000_009_000, context: ["used": 776256, "window": 1000000]),
                                    session("s2", "整理发布说明", "waiting", "D:/ProgrammingProjects/nex_bot/.claude/worktrees/zen", 1_800_000_008_000, context: ["used": 42000, "window": 200000]),
                                    session("s3", "邮箱服务添加域名", "stopped", "D:/ProgrammingProjects/nex_mail", 1_800_000_007_000),
                                    session("s4", "a-stock-data 借鉴", "idle", "D:/ProgrammingProjects/nex_stock", 1_800_000_006_000, engine: "codex"),
                                    session("s5", "桌面端打开的会话", "idle", "D:/ProgrammingProjects/nex_bot", 1_800_000_005_000, engine: "agy", liveIn: "desktop")],
                       "requests": []]
        case "/api/cli-agents/models":
            payload = ["current": "sonnet[1m]", "models": [["id": "opus", "label": "Opus"], ["id": "sonnet", "label": "Sonnet"], ["id": "auto/claude-opus-5-5[1m]", "label": "Claude Opus 5.5 · routing group"]]]
        case "/api/cli-agents/dirs":
            let path = query.first { $0.name == "path" }?.value ?? ""
            payload = path.isEmpty
                ? ["path": "", "exists": true, "entries": [["name": "C:\\", "path": "C:\\"], ["name": "D:\\", "path": "D:\\"]]]
                : ["path": path, "parent": "D:/ProgrammingProjects", "exists": true, "git": true,
                   "entries": [["name": "android", "path": path + "/android"], ["name": "apps", "path": path + "/apps"], ["name": "docs", "path": path + "/docs"],
                               ["name": "server", "path": path + "/server"], ["name": "src", "path": path + "/src"]]]
        case "/api/cli-agents/branches":
            payload = ["git": true, "current": "main", "dirty": false, "branches": ["main", "release/apple-0.2.6"], "worktrees": []]
        case "/api/cli-agents/stats/overview":
            // the screenshot's month: this month's first days lit, ending today
            let fmt = DateFormatter()
            fmt.timeZone = TimeZone(identifier: "Asia/Shanghai"); fmt.dateFormat = "yyyy-MM-dd"
            let tokens = [828_000_000, 264_000_000, 60_000_000, 118_000_000, 384_000_000]
            let days: [[String: Any]] = tokens.enumerated().map { index, total in
                ["date": fmt.string(from: Date().addingTimeInterval(Double(index - tokens.count + 1) * 86_400)), "totalTokens": total, "activeTimeMs": 3_600_000, "level": 2]
            }
            let metric: [String: Any] = ["coverage": "none"]
            payload = ["configured": true, "period": "30d", "calendar": days, "devices": [], "availableAgents": [], "availableModels": [],
                       "summary": ["totalTokens": 1_654_000_000, "inputTokens": 0, "outputTokens": 0, "cacheReadTokens": 0, "cacheWriteTokens": 0,
                                   "reasoningTokens": 0, "cacheHitRate": metric, "outputTps": metric, "activeTimeMs": 0, "activeDays": 22,
                                   "currentStreakDays": 22, "longestStreakDays": 22, "sessionCount": 0, "childSessionCount": 0, "modelRequestCount": 0,
                                   "toolCallCount": 0, "skillUseCount": 0, "codeAddedLines": 0, "codeRemovedLines": 0, "codeFileTouchCount": 0]]
        case "/api/cli-agents/items":
            payload = ["items": [["id": "u1", "ts": 1_800_000_000_000, "kind": "user", "text": "侧栏再优化一下，状态要一眼看出来"],
                                 ["id": "a1", "ts": 1_800_000_001_000, "kind": "assistant", "text": "好的，我先看一下现在的列表结构。"]], "more": false]
        default:
            payload = ["requests": [], "items": [], "more": false]
        }
        let data = try! JSONSerialization.data(withJSONObject: payload)
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: ["Content-Type": "application/json"])!, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: data)
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

final class AgentRenderingTests: XCTestCase {
    #if os(iOS)
    @MainActor func testPhoneTabDragFollowsSegmentPositions() {
        let right = CGSize(width: 48, height: 4)
        let left = CGSize(width: -48, height: 4)
        XCTAssertEqual(PhoneWorkspaceSwitch.dragTarget(right, layoutDirection: .leftToRight), .agent)
        XCTAssertEqual(PhoneWorkspaceSwitch.dragTarget(left, layoutDirection: .leftToRight), .bot)
        XCTAssertEqual(PhoneWorkspaceSwitch.dragTarget(right, layoutDirection: .rightToLeft), .bot)
        XCTAssertEqual(PhoneWorkspaceSwitch.dragTarget(left, layoutDirection: .rightToLeft), .agent)
        XCTAssertNil(PhoneWorkspaceSwitch.dragTarget(.zero, layoutDirection: .leftToRight))
        XCTAssertNil(PhoneWorkspaceSwitch.dragTarget(CGSize(width: 20, height: 1), layoutDirection: .leftToRight))
        XCTAssertNil(PhoneWorkspaceSwitch.dragTarget(CGSize(width: 45, height: 40), layoutDirection: .leftToRight))
    }

    func testLiveActivityEndTimerTracksNewWorkAndReplacementReports() {
        var state = NexActivityAttributes.ContentState()
        let empty = state.ending
        XCTAssertEqual(empty?.delay, .seconds(60))
        state.unread = 1
        state.items = [.init(key: "agent", phase: "done", title: "助手", preview: "已更新", since: 1)]
        let unread = state.ending
        XCTAssertNotEqual(unread, empty)
        XCTAssertEqual(unread?.delay, .seconds(180))
        state.items = [.init(key: "agent", phase: "done", title: "助手", preview: "已更新", since: 2)]
        XCTAssertNotEqual(state.ending, unread, "a new report at the same count needs its own grace period")
        state.working = 1
        XCTAssertNil(state.ending)
        state.working = 0
        state.waiting = 1
        XCTAssertNil(state.ending)
    }

    @MainActor func testAgentSwitcherKeepsOldDetailCoveredUntilPeerSelection() {
        var picker = AgentTeamSwitchState()
        XCTAssertFalse(picker.coversDetail)
        picker.showing = true
        XCTAssertTrue(picker.coversDetail)
        picker.showing = false
        XCTAssertFalse(picker.coversDetail)
        XCTAssertNil(picker.destination)

        picker.showing = true
        picker.choose("win:claude:s2")
        XCTAssertFalse(picker.showing)
        XCTAssertTrue(picker.coversDetail)
        XCTAssertEqual(picker.destination, "win:claude:s2")
    }
    #endif

    @MainActor private func model() async throws -> CliAgentsModel {
        let session = CoreClient.makeSession(protocolClasses: [AgentFixtureProtocol.self])
        let client = CoreClient(origin: try CoreOrigin("https://agent-fixture.example.test"), token: "synthetic", session: session)
        let model = CliAgentsModel(client: { client }, defaults: UserDefaults(suiteName: "agent-render-\(UUID().uuidString)")!)
        await model.refresh()
        XCTAssertEqual(model.sessions.count, 5)
        return model
    }

    @MainActor func testTimelineCacheTracksEditsImagesAndWindowChanges() {
        let cache = AgentTimelineCache()
        var user = CliItem(id: "u", ts: 10, kind: .user, text: "**问题**")
        let first = cache.turns(from: [.user(user)])
        XCTAssertEqual(first.first?.question, "问题")
        XCTAssertEqual(cache.turns(from: [.user(user)]), first)
        user.text = ""
        XCTAssertEqual(cache.turns(from: [.user(user)]).first?.question, "消息")
        user.images = ["photo"]
        XCTAssertEqual(cache.turns(from: [.user(user)]).first?.question, "图片消息")
        let earlier = CliItem(id: "old", ts: 1, kind: .user, text: "之前")
        let interrupt = CliItem(id: "stop", ts: 2, kind: .user, text: "[Request interrupted by user]")
        user.ts = 11
        let window: [CliBlock] = [.user(earlier), .user(interrupt), .user(user)]
        XCTAssertEqual(cache.turns(from: window), AgentTimelineBuilder.turns(from: window))
        XCTAssertEqual(cache.turns(from: window).last?.index, 2)
        XCTAssertTrue(cache.turns(from: []).isEmpty)
        XCTAssertEqual(cache.turns(from: [.user(user)]).first?.ts, 11)
    }

    @MainActor func testPresentationCacheKeepsHistoryAndRefreshesLiveRows() throws {
        let cache = AgentPresentationCache()
        let owner = ObjectIdentifier(self)
        var session = CliSession(key: "first", deviceId: "dev", nativeId: "s", cwd: "/app", state: .running)
        var transcript = CliAgentsModel.Transcript()
        transcript.loaded = true
        let info = try JSONDecoder().decode(CliTurnInfo.self, from: Data(
            #"{"state":"running","startedAt":2,"hasDetails":true,"revision":"r1","provisionalId":"a"}"#.utf8))
        transcript.items = [
            CliItem(id: "h", ts: 1, kind: .user, text: "之前"),
            CliItem(id: "u", ts: 2, kind: .user, text: "问题", turnId: "turn", turnInfo: info),
            CliItem(id: "a", ts: 4, kind: .assistant, text: "甲", seq: 3, turnId: "turn")
        ]
        var queued = try JSONDecoder().decode(CliQueuedEntry.self, from: Data(
            #"{"id":"q","version":1,"text":"排队","status":"sent","createdAt":3}"#.utf8))
        var direct: [AgentPendingSend] = []
        func render(_ memo: AgentPresentationCache) -> AgentPresentationCache.Presentation {
            memo.presentation(transcript, owner: owner, session: session, active: true, running: true,
                              pendingCodexTurn: false, direct: direct, guides: [], entries: [queued], anchors: [:])
        }
        let initial = render(cache)
        XCTAssertEqual(initial.queuedRows?.map(\.id), ["h", "u", "outbox:q", "a"])
        XCTAssertTrue(render(cache).rows.last === initial.rows.last)
        transcript.items[1].turnInfo?.revision = "r2"
        transcript.items[1].turnInfo?.pages = ["/app/index.html"]
        transcript.items[2].text = "乙"
        let next = render(cache)
        XCTAssertEqual(initial.rows.dropLast(), next.rows.dropLast())
        XCTAssertTrue(initial.rows[1] === next.rows[1])
        XCTAssertFalse(initial.rows.last === next.rows.last)
        XCTAssertEqual(next.queuedRows, render(AgentPresentationCache()).queuedRows)
        XCTAssertEqual(next.last?.conclusion?.text, "乙")
        XCTAssertEqual(next.rows.last?.footer?.pages, ["/app/index.html"])
        transcript.items[2].ts = 3
        XCTAssertEqual(render(cache).queuedRows?.map(\.id), ["h", "u", "a", "outbox:q"])
        transcript.items[0].text = "改写"
        XCTAssertEqual(render(cache).turns.first?.question, "改写")
        queued = try JSONDecoder().decode(CliQueuedEntry.self, from: Data(
            #"{"id":"q","version":2,"text":"修改","status":"sent","createdAt":3}"#.utf8))
        XCTAssertEqual(render(cache).queuedRows?.last?.queuedEntry?.text, "修改")
        direct = [AgentPendingSend(text: "待发", at: 2, known: ["h", "u"])]
        XCTAssertEqual(render(cache).turns.last?.question, "待发")
        direct[0].text = "重写"
        XCTAssertEqual(render(cache).turns.last?.question, "重写")
        transcript.epoch = 7
        session.key = "second"
        XCTAssertEqual(render(cache).target?.key, "second")
        XCTAssertEqual(render(cache).target?.epoch, 7)
        transcript.items[2].replyPhase = "final"
        transcript.items[1].turnInfo?.provisionalId = nil
        XCTAssertEqual(render(cache).translatable, ["a"])
        XCTAssertEqual(render(cache).conclusions, ["a"])
        XCTAssertNil(render(cache).target)
    }

    @MainActor func testPlainCaptionAndImagePaths() {
        let plain = AgentImageMessage.contents(of: " \n**正文** ![图](https://example.org/img)\t")
        XCTAssertEqual(plain.caption, "**正文** ![图](https://example.org/img)")
        XCTAssertTrue(plain.images.isEmpty)
        let path = "/api/cli-agents/images/12345678-1234-1234-1234-123456789abc"
        let media = AgentImageMessage.contents(of: " 说明 ![图](\(path)?ticket=x)\n\(path)")
        XCTAssertEqual(media.caption, "说明")
        XCTAssertEqual(media.images.map { $0.path }, [path])
    }

    /// The list (new-session button, pinned 进行中 with state dots, projects as headings) beside the new-session page.
    @MainActor func testListAndNewSessionPage() async throws {
        let model = try await model()
        model.select("win:claude:s1")
        let view = HStack(spacing: 14) {
            AgentSessionList(model: model, selected: model.selectedKey, onSelect: { _ in }, onCreate: {}, onNew: { _, _ in })
                .frame(width: 300)
                .background(Theme.sidebar, in: RoundedRectangle(cornerRadius: 18))
            AgentNewSessionPage(model: model, target: AgentNewTarget(deviceId: "win", cwd: "D:/ProgrammingProjects/nex_bot")) { _ in }
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 18))
        }
        .padding(16).background(Theme.background)
        try await snapshot(view, name: "agent-list-and-new-session", size: CGSize(width: 1100, height: 680), wait: 900)
    }

    /// The new-session page as the web draws it: heatmap with the streak beside its title and a plain year,
    /// the three chips side by side, and model with effort in one menu beside the add button.
    @MainActor func testNewSessionHeatmapAndComposer() async throws {
        let model = try await model()
        let client = CoreClient(origin: try CoreOrigin("https://agent-fixture.example.test"), token: "synthetic",
                                session: CoreClient.makeSession(protocolClasses: [AgentFixtureProtocol.self]))
        let view = AgentNewSessionPage(model: model, client: client, target: AgentNewTarget(deviceId: "win", cwd: "D:/ProgrammingProjects/nex_bot")) { _ in }
        try await snapshot(view, name: "agent-new-session-heatmap", size: CGSize(width: 1000, height: 800), wait: 1500)
    }

    @MainActor func testFolderBrowser() async throws {
        let model = try await model()
        let view = AgentDirectoryBrowser(model: model, deviceId: "win", start: AgentDirChoice(path: "D:/ProgrammingProjects/nex_bot", create: false)) { _, _ in }
            .background(Theme.card)
        try await snapshot(view, name: "agent-folder-browser", size: CGSize(width: 440, height: 460), wait: 700)
    }

    @MainActor func testDesktopSessionKeepsComposer() async throws {
        let model = try await model()
        let workspace = WorkspaceStore(client: CoreClient(origin: try CoreOrigin("https://agent-fixture.example.test"), token: "synthetic", session: CoreClient.makeSession(protocolClasses: [AgentFixtureProtocol.self])))
        let view = AgentSessionDetail(model: model, workspace: workspace, key: "win:agy:s5", openAssistant: { _ in }, onKeyChange: { _ in })
            .background(Theme.card)
        try await snapshot(view, name: "agent-desktop-session-composer", size: CGSize(width: 760, height: 560), wait: 900)
    }

    @MainActor func testLaunchRendersLocalImage() async throws {
        let model = try await model()
        let png = try XCTUnwrap(Data(base64Encoded: "iVBORw0KGgoAAAANSUhEUgAAABgAAAAQCAIAAACDRijCAAAAH0lEQVR4nGNQndtFEH1ujyOIGEYNGjVo1KBRgygzCACuuFsf4G36ZgAAAABJRU5ErkJggg=="))
        let image = CliImageUpload(name: "local-shot.png", data: png)
        let key = model.launch(CliLaunchRequest(deviceId: "win", engine: .claude, cwd: "D:/ProgrammingProjects/nex_bot", images: [image]))
        let launch = try XCTUnwrap(model.launches.first { $0.key == key })
        XCTAssertEqual(launch.phase, .starting)
        XCTAssertEqual(CliLaunches.messagePreview(launch.request.message, images: launch.request.images), "")
        let workspace = WorkspaceStore(client: CoreClient(origin: try CoreOrigin("https://agent-fixture.example.test"), token: "synthetic", session: CoreClient.makeSession(protocolClasses: [AgentFixtureProtocol.self])))
        let view = AgentSessionDetail(model: model, workspace: workspace, key: key, openAssistant: { _ in }, onKeyChange: { _ in })
            .background(Theme.card)
        try await snapshot(view, name: "agent-launch-local-image", size: CGSize(width: 760, height: 560), wait: 600)
    }

    @MainActor func testUsageTrendFillsOnlyIntervalsBetweenSamples() throws {
        func point(_ bucket: String) throws -> CliStatsTrendPoint {
            let json = """
            {"bucket":"\(bucket)","totalTokens":100,"inputTokens":80,"cacheReadTokens":5,"outputTokens":20,
             "cacheHitRate":{"coverage":"unavailable"},"outputTps":{"coverage":"unavailable"}}
            """
            return try JSONDecoder().decode(CliStatsTrendPoint.self, from: Data(json.utf8))
        }
        let hourly = try [point("2026-12-13 12:00"), point("2026-12-13 04:00")]
        let total = AgentStatsPlot.usage(hourly, structure: false, granularity: "hour")
        XCTAssertEqual(total.buckets, (4...12).map { String(format: "2026-12-13 %02d:00", $0) })
        XCTAssertEqual(total.series[0].values, [100, 0, 0, 0, 0, 0, 0, 0, 100])
        let stacked = AgentStatsPlot.usage(hourly, structure: true, granularity: "hour")
        XCTAssertEqual(stacked.buckets, total.buckets)
        XCTAssertTrue(stacked.series.allSatisfy { $0.values[4] == 0 })
        XCTAssertEqual(stacked.totals.reduce(0, +), 200)
        let days = try [point("2024-02-28"), point("2024-03-01")]
        XCTAssertEqual(AgentStatsPlot.usage(days, structure: false).buckets, ["2024-02-28", "2024-02-29", "2024-03-01"])
        let months = try [point("2026-12"), point("2027-02")]
        XCTAssertEqual(AgentStatsPlot.usage(months, structure: false).buckets, ["2026-12", "2027-01", "2027-02"])
        XCTAssertTrue(AgentStatsPlot.usage([], structure: false).buckets.isEmpty)
    }

    @MainActor func testComposerCacheRateFollowsTheSessionContext() throws {
        func rate(_ context: CliContextUsage?) -> Double? {
            AgentComposerTelemetrySnapshot.build(context: context, quotas: nil, isRunning: false,
                                                  engine: .zcode, deviceId: "mac").cacheHitRate
        }
        let json = #"{"used":83985,"window":272000,"cacheHitRate":0.875}"#
        let usage = try JSONDecoder().decode(CliContextUsage.self, from: Data(json.utf8))
        XCTAssertTrue(CliContext.summary(usage).contains("31%"))
        XCTAssertEqual(rate(usage), 87.5)
        XCTAssertEqual(rate(.init(used: 420, cacheHitRate: 0)), 0)
        XCTAssertEqual(rate(.init(used: 420, cacheHitRate: 1)), 100)
        XCTAssertNil(rate(.init(used: 420, cacheHitRate: 1.1)))
        XCTAssertNil(rate(.init(used: 420)))
        XCTAssertNil(rate(nil))
    }

    @MainActor func testComposerQuotaFollowsSelectedAccountAndHidesEmptyReports() throws {
        let json = """
        {"configured":true,"devices":[
          {"installationId":"mac","osType":"macOS","agents":[
            {"harnessId":"codex","accountId":"a","observedAt":"2026-12-01T10:15:00Z","status":"stale",
             "windows":[{"label":"weekly","windowMinutes":10080,"usedPercent":63,"pace":"idle"}]}]},
          {"installationId":"win","osType":"windows","agents":[
            {"harnessId":"codex","accountId":"b","observedAt":"2026-12-01T11:20:00Z","status":"ready",
             "windows":[{"label":"weekly","windowMinutes":10080,"usedPercent":37,"pace":"ok"}]}]}
        ]}
        """
        let quotas = try JSONDecoder().decode(CliStatsQuotasResponse.self, from: Data(json.utf8))
        func snapshot(_ source: CliStatsQuotasResponse?, failed: Bool = false) -> AgentComposerTelemetrySnapshot {
            AgentComposerTelemetrySnapshot.build(context: nil, quotas: source, quotaReadFailed: failed,
                                                  isRunning: false, engine: .codex, deviceId: "win")
        }
        let initial = snapshot(quotas)
        XCTAssertEqual(initial.accounts.count, 2)
        XCTAssertEqual(initial.selectedAccount(nil)?.weekly?.remainingPercent, 63)
        let remote = try XCTUnwrap(initial.accounts.first { $0.accountID == "a" })
        XCTAssertEqual(remote.statusLabel, "充裕")
        XCTAssertEqual(remote.weekly?.remainingPercent, 37)
        XCTAssertNotNil(remote.sampledAt)
        let failed = snapshot(quotas, failed: true)
        XCTAssertEqual(failed.quotaMessage, "刷新失败")
        XCTAssertEqual(failed.selectedAccount(remote.id)?.sampledAt, remote.sampledAt)
        let empty = try JSONDecoder().decode(CliStatsQuotasResponse.self, from: Data(#"{"configured":true,"devices":[]}"#.utf8))
        XCTAssertFalse(snapshot(empty).showsQuota)
        XCTAssertFalse(snapshot(nil).showsQuota)
    }

    @MainActor func testCodexLocalWaitSurvivesEarlyDetails() throws {
        let pending = AgentPendingSend(text: "核对一下", at: 1, known: [])
        let json = #"{"state":"ended","startedAt":1,"endedAt":5001,"hasDetails":true,"revision":"r1","nativeComplete":false}"#
        var info = try JSONDecoder().decode(CliTurnInfo.self, from: Data(json.utf8))
        var prompt = CliItem(id: "prompt", ts: 1, kind: .user, text: pending.text, turnId: "turn", turnInfo: info)
        XCTAssertTrue(pending.awaitingAgent(in: [prompt], engine: .codex))
        info.state = .running
        prompt.turnInfo = info
        XCTAssertTrue(pending.awaitingAgent(in: [prompt], engine: .codex))
        var reply = CliItem(id: "reply", ts: 5002, kind: .assistant, text: "已核对", turnId: "turn")
        reply.replyPhase = "final"
        XCTAssertFalse(pending.awaitingAgent(in: [prompt, reply], engine: .codex))
        info.state = .ended
        info.nativeComplete = true
        prompt.turnInfo = info
        XCTAssertFalse(pending.awaitingAgent(in: [prompt], engine: .codex))
    }

    /// A running session: the working dots under the reply, the context ring in the box.
    @MainActor func testRunningSessionWithContext() async throws {
        let model = try await model()
        let workspace = WorkspaceStore(client: CoreClient(origin: try CoreOrigin("https://agent-fixture.example.test"), token: "synthetic", session: CoreClient.makeSession(protocolClasses: [AgentFixtureProtocol.self])))
        let view = AgentSessionDetail(model: model, workspace: workspace, key: "win:claude:s1", openAssistant: { _ in }, onKeyChange: { _ in })
            .background(Theme.card)
        try await snapshot(view, name: "agent-running-session", size: CGSize(width: 760, height: 560), wait: 900)
        let ring = VStack(spacing: 12) {
            ForEach([CliContextUsage(used: 50_000, window: 200_000), CliContextUsage(used: 776_256, window: 1_000_000), CliContextUsage(used: 950_000, window: 1_000_000)], id: \.used) { usage in
                HStack { AgentContextRing(usage: usage); Text(CliContext.summary(usage)).font(.caption) }
            }
            AgentWorkingRow(engine: .claude, label: "执行中", byline: true)
        }
        .padding(20).background(Theme.background)
        try await snapshot(ring, name: "agent-context-rings", size: CGSize(width: 420, height: 260), wait: 300)
    }

    #if os(iOS)
    private final class PhoneDarkNavFixtureProtocol: URLProtocol, @unchecked Sendable {
        override class func canInit(with request: URLRequest) -> Bool { true }
        override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
        override func startLoading() {
            let url = request.url!
            let query = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
            var status = 200
            let payload: Any
            switch url.path {
            case "/api/state":
                payload = [
                    "sync": ["coreId": "nav", "bootId": "fixture"],
                    "bots": [["id": "fixture-bot", "name": "调度"], ["id": "other", "name": "门店经营数据和每周销售报表助手", "unread_count": 3]],
                    "cliAgents": ["needsYou": 2, "waiting": 2, "running": 0]
                ] as [String: Any]
            case "/api/cli-agents":
                let cap: [String: Any] = ["version": 1, "engines": ["claude", "codex", "agy"], "terminal": ["name": "herdr-core", "version": "0.1.21", "ready": true], "features": ["launchOptions", "models", "dirs", "attach", "gitBranch"]]
                let nowMs = Int(Date().timeIntervalSince1970 * 1000)
                func session(_ device: String, _ id: String, _ title: String, _ state: String, _ cwd: String, _ minsAgo: Int, engine: String = "claude", online: Bool = true) -> [String: Any] {
                    ["key": "\(device):\(engine):\(id)", "deviceId": device, "hidden": false, "online": online, "engine": engine, "nativeId": id, "configDir": "",
                     "cwd": cwd, "title": title, "state": state, "lastActivityAt": nowMs - minsAgo * 60_000, "repoRoot": cwd]
                }
                payload = [
                    "devices": [
                        ["id": "mac-mini", "name": "工作室 Mac", "online": true, "cliAgents": cap],
                        ["id": "win-box", "name": "办公室 PC", "online": false, "cliAgents": cap]
                    ],
                    "sessions": [
                        session("mac-mini", "s1", "统一 Bot 与 Agent 导航", "running", "/Users/demo/work/nex_bot", 5, engine: "claude"),
                        session("mac-mini", "s2", "修复深色目录选择器对比度", "idle", "/Users/demo/work/nex_bot", 35, engine: "codex"),
                        session("mac-mini", "s3", "邮箱服务检查", "stopped", "/Users/demo/work/nex_mail", 90, engine: "agy"),
                        session("win-box", "s4", "离线电脑的历史排查", "stopped", "D:/work/nex_bot", 120, engine: "claude", online: false)
                    ],
                    "requests": []
                ]
            case "/api/cli-agents/dirs":
                let path = query.first { $0.name == "path" }?.value ?? ""
                if path == "/Users/fail" {
                    status = 500
                    payload = ["error": "目录读取超时，请检查电脑连接"]
                } else if path == "/Users/new-project" {
                    payload = ["path": path, "parent": "/Users", "exists": false, "entries": []]
                } else if path.isEmpty {
                    payload = ["path": "", "exists": true, "entries": [["name": "/", "path": "/"], ["name": "Users", "path": "/Users"]]]
                } else {
                    payload = ["path": path, "parent": "/", "exists": true, "git": false,
                               "entries": [["name": "demo", "path": "/Users/demo"], ["name": "Shared", "path": "/Users/Shared"]]]
                }
            case "/api/cli-agents/items":
                payload = ["items": [
                    ["id": "u1", "ts": 1_800_000_000_000, "kind": "user", "text": "检查 iOS 深色导航栏与项目标题层级"],
                    ["id": "a1", "ts": 1_800_000_001_000, "kind": "assistant", "text": "在列表底部切换 Bot 和 Agent。点会话标题可以查看同一项目中的其他会话。"]
                ], "more": false]
            default:
                payload = ["requests": [], "items": [], "more": false]
            }
            let data = try! JSONSerialization.data(withJSONObject: payload)
            client?.urlProtocol(self, didReceive: HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: ["Content-Type": "application/json"])!, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: data)
            client?.urlProtocolDidFinishLoading(self)
        }
        override func stopLoading() {}
    }

    @MainActor func testPhoneDarkDirectoryBrowserStates() async throws {
        let session = CoreClient.makeSession(protocolClasses: [PhoneDarkNavFixtureProtocol.self])
        let client = CoreClient(origin: try CoreOrigin("https://nav-fixture.example.test"), token: "synthetic", session: session)
        let model = CliAgentsModel(client: { client }, defaults: UserDefaults(suiteName: "nav-dir-\(UUID().uuidString)")!)
        await model.refresh()

        XCTAssertEqual(model.devices.count, 2)
        for (state, path) in [("loaded", "/Users"), ("error", "/Users/fail"), ("missing", "/Users/new-project")] {
            let view = AgentDirectoryBrowser(model: model, deviceId: "mac-mini", start: AgentDirChoice(path: path, create: false)) { _, _ in }
            try await snapshot(view, name: "ios-dark-directory-\(state)", size: CGSize(width: 390, height: 540), wait: 700, dark: true)
        }
    }

    @MainActor func testPhoneDarkNavigationAndGrouping() async throws {
        let session = CoreClient.makeSession(protocolClasses: [PhoneDarkNavFixtureProtocol.self])
        let client = CoreClient(origin: try CoreOrigin("https://nav-fixture.example.test"), token: "synthetic", session: session)
        let defaults = UserDefaults(suiteName: "nav-group-\(UUID().uuidString)")!
        defaults.set(false, forKey: "nexagent.mobileTimeSort")
        let model = CliAgentsModel(client: { client }, defaults: defaults)
        let workspace = WorkspaceStore(client: client)
        let nav = Navigation(workspace: workspace, agents: model)
        nav.rootTab = .agent
        await model.refresh()
        XCTAssertEqual(model.sessions.count, 4)
        model.select("mac-mini:claude:s1")

        let groupedList = AgentSessionList(model: model, selected: model.selectedKey, onSelect: { _ in }, onCreate: {}, onNew: { _, _ in })
            .modifier(PhoneDirectoryNavigation(tab: .agent, nav: nav, botSearchOpen: false))
            .background(Theme.nexAgentCanvas)
            .environment(nav)
            .defaultAppStorage(defaults)
        try await snapshot(groupedList, name: "ios-dark-agent-grouped-hierarchy", size: CGSize(width: 390, height: 844), wait: 800, dark: true)

        let detail = NavigationStack(path: .constant([1])) {
            Color.clear
                .navigationDestination(for: Int.self) { _ in
                    AgentSessionDetail(model: model, workspace: workspace, key: "mac-mini:claude:s1", openAssistant: { _ in }, onKeyChange: { _ in })
                }
        }
        .environment(nav)
        try await snapshot(detail, name: "ios-dark-agent-detail-title", size: CGSize(width: 390, height: 844), wait: 900, dark: true)

        let previousStack = nav.stackID
        nav.selectTab(.agent)
        XCTAssertNotEqual(nav.stackID, previousStack)
        XCTAssertNil(model.pendingNavigationKey)
        nav.selectTab(.bot)
        await workspace.refresh()
        XCTAssertEqual(workspace.bot("fixture-bot")?.name, "调度")
        XCTAssertEqual(nav.botUnreadCount, 3)
        nav.openChat("fixture-bot")
        XCTAssertEqual(nav.currentBotID, "fixture-bot")
        let chat = NavigationStack(path: nav.phonePath(.bot)) {
            Theme.canvas
                .modifier(PhoneDirectoryNavigation(tab: .bot, nav: nav, botSearchOpen: false))
                .navigationDestination(for: Navigation.Route.self) { route in
                    if case .chat(let id) = route {
                        Theme.canvas
                            .navigationBarTitleDisplayMode(.inline)
                            .toolbar {
                                BotChatToolbar(workspace: workspace, botID: id, nav: nav, isPhone: true, switchingAssistant: .constant(false))
                            }
                    }
                }
        }
        .environment(nav)
        .environment(ContactPreferences(defaults: defaults))
        try await snapshot(chat, name: "ios-dark-bot-chat-toolbar", size: CGSize(width: 390, height: 844), wait: 700, dark: true)
        nav.openChat("other")
        XCTAssertEqual(nav.path, [.chat("other")])
        try await snapshot(chat, name: "ios-dark-bot-long-title", size: CGSize(width: 320, height: 640), wait: 700, dark: true)
        nav.selectTab(.agent)
        nav.openDirectory(.bot)
        XCTAssertTrue(nav.path.isEmpty)
        nav.openDirectory(.agent)
        XCTAssertNil(model.pendingNavigationKey)
        nav.selectTab(.bot, target: "fixture-bot")
        XCTAssertEqual(nav.path, [.chat("fixture-bot")])
        nav.phonePath(.bot).wrappedValue = []
        XCTAssertTrue(nav.path.isEmpty)
    }
    #endif

    @MainActor private func snapshot<V: View>(_ view: V, name: String, size: CGSize, wait: Int, dark: Bool = false) async throws {
        #if os(macOS)
        let host = NSHostingView(rootView: view)
        let window = NSWindow(contentRect: NSRect(origin: .zero, size: size), styleMask: [.borderless], backing: .buffered, defer: false)
        window.contentView = host
        host.frame = window.contentView!.bounds
        window.orderFront(nil)
        defer { window.orderOut(nil) }
        try await Task.sleep(for: .milliseconds(wait))
        host.layoutSubtreeIfNeeded()
        let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: bitmap)
        let image = NSImage(size: host.bounds.size)
        image.addRepresentation(bitmap)
        #else
        let host = UIHostingController(rootView: view)
        let phoneSize = size.width <= 390 ? size : CGSize(width: 390, height: 844)
        let window = UIWindow(frame: CGRect(origin: .zero, size: phoneSize))
        window.overrideUserInterfaceStyle = dark ? .dark : .unspecified
        window.rootViewController = host
        window.makeKeyAndVisible()
        defer { window.isHidden = true }
        try await Task.sleep(for: .milliseconds(wait))
        host.view.layoutIfNeeded()
        let image = UIGraphicsImageRenderer(bounds: host.view.bounds).image { _ in host.view.drawHierarchy(in: host.view.bounds, afterScreenUpdates: true) }
        #endif
        let attachment = XCTAttachment(image: image)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
