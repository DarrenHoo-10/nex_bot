import XCTest
@testable import NexClientKit

nonisolated(unsafe) private let fullState: [String: Any] = [
    "sync": syncJSON(),
    "bots": [
        ["id": "b1", "name": "工作助手", "instructions": "整理信息", "version": 3, "read_seq": 2, "appearance_json": "{\"kind\":\"plush\",\"id\":\"green\"}", "appearance_version": 4,
         "policy_version": 5, "policy_json": "{\"tools\":[\"memory.search\",\"device.exec\"]}", "expertise_json": "[\"写作\",\"检索\"]", "unread_count": 1],
        ["id": "b2", "name": "研究伙伴", "version": 1, "policy_version": 1, "policy_json": "{\"tools\":[]}", "expertise_json": "[]"],
    ],
    "approvals": [], "tasks": [],
    "conversations": [],
    "routines": [["id": "r1", "bot_id": "b1", "name": "每日计划", "prompt": "做计划", "schedule_kind": "daily", "interval_ms": NSNull(), "local_time": "09:00", "time_zone": "Asia/Shanghai", "enabled": 1, "next_due_at": 1_760_000_000_000, "version": 7, "created_at": 1],
                 ["id": "r2", "bot_id": "b1", "name": "间隔", "prompt": "p", "schedule_kind": "interval", "interval_ms": 1_800_000, "local_time": NSNull(), "time_zone": "UTC", "enabled": 0, "next_due_at": NSNull(), "version": 2, "created_at": 2],
                 ["id": "r3", "bot_id": "b1", "name": "一次", "prompt": "p", "schedule_kind": "once", "enabled": 1, "version": 1]],
    "occurrences": [["id": "o1", "routine_id": "r1", "routine_version": 7, "scheduled_at": 1_760_000_000_000, "status": "succeeded", "task_id": "t1", "created_at": 1, "bot_id": "b1", "name": "每日计划"]],
    "connectors": [["id": "c1", "name": "团队库", "url": "http://127.0.0.1:9/mcp", "transport": "http", "enabled": true, "version": 6, "hasToken": true,
                    "tools": [["name": "echo", "description": "回显", "inputSchema": ["type": "object"]], ["name": "q", "inputSchema": ["type": "object"]]],
                    "checkedAt": 1_760_000_000_000, "error": NSNull(), "grants": [["botId": "b1", "tools": ["echo"]]]]],
    "devices": [["id": "d1", "name": "Mac", "status": "bound", "capabilities_json": "[\"exec\"]"], ["id": "d2", "name": "旧", "status": "revoked"]],
    "onlineDevices": ["d1"],
    "memories": [["id": "m1", "scope": "bot", "bot_id": "b1", "title": "偏好", "version": 4, "updated_at": 1_760_000_000_000, "content": "喜欢短句"],
                 ["id": "m2", "scope": "workspace", "bot_id": NSNull(), "title": "共享", "version": 1, "updated_at": 1_760_000_000_000, "content": "x"],
                 ["id": "m3", "scope": "bot", "bot_id": "b2", "title": "他人", "version": 1, "updated_at": 1, "content": "y"]],
    "journal": [["task_id": "t1", "bot_id": "b1", "objective": "目标", "result": "结果", "created_at": 1_760_000_000_000]],
    "usage": [["bot_id": "b1", "calls": 3, "input_tokens": 1200, "output_tokens": 80]],
    "config": ["id": "default", "provider_id": "openai", "endpoint": "https://api.example.com/v1", "default_model": "m", "configured": true],
    "node": ["status": "ready", "origin": "http://x", "root": "/tmp/r", "exec": true, "computer": false, "computerSupported": false, "deviceId": "d1", "connected": true,
             "unknownCalls": [["call_id": "k1", "capability": "device.exec", "arguments_json": "{\"command\":\"ls\"}", "version": 9]], "hosted": false],
    "memoryEngine": ["provider": "hindsight", "release": "0.10", "status": "connected", "revision": "rev1", "forgetting": 0, "pending": 2, "failed": 0, "quarantined": 1, "error": NSNull(), "service": "ready"],
    "memoryPlugin": ["providers": [["id": "hindsight", "name": "Hindsight", "protocol": "HTTP API v1 · 0.10.3"]], "provider": "hindsight", "enabled": true, "endpoint": "https://m.example", "hasToken": true, "restartRequired": true, "status": "ready", "error": NSNull()],
    "directory": [["id": "x"]], "hostDeviceId": "d1", "address": "http://127.0.0.1:1", "dataDir": "/data", "runtime": "Pi 1.0.4", "lanEnabled": true,
    "delegations": [["id": "g1", "call_id": "c", "parent_task_id": "t1", "sender_bot_id": "b1", "receiver_bot_id": "b2", "child_task_id": "t2", "depth": 1, "status": "running"]],
]

@MainActor
final class ActionsTests: XCTestCase {
    func makeStore(_ core: StubCore) -> WorkspaceStore {
        WorkspaceStore(client: core.client(), timing: SyncTiming(debounce: 0.01, fallbackInterval: 100, backoff: Backoff(initial: 0.01, maximum: 0.01)))
    }
    /// Returns the canned state for `/api/state`, `response` for everything else.
    func loaded(_ response: @escaping @Sendable (RecordedRequest) -> StubResponse = { _ in .json(["ok": true]) }) async -> (StubCore, WorkspaceStore) {
        let core = StubCore()
        core.handle { r in r.path == "/api/state" ? .json(fullState) : response(r) }
        let store = makeStore(core); await store.refresh()
        return (core, store)
    }

    // MARK: 新话题

    func testNewTopicRequestAndResult() async throws {
        let (core, store) = await loaded { r in r.path == "/api/agents/topic" ? .json(["marked": true]) : .json(["ok": true]) }
        let stateRequests = core.recorded("/api/state").count
        let marked = try await store.startNewTopic(botID: "b1")
        XCTAssertTrue(marked)
        let requests = core.recorded("/api/agents/topic")
        XCTAssertEqual(requests.count, 1)
        XCTAssertEqual(requests[0].method, "POST")
        XCTAssertEqual(requests[0].json["botId"] as? String, "b1"); XCTAssertEqual(requests[0].json.count, 1)
        XCTAssertGreaterThan(core.recorded("/api/state").count, stateRequests, "the action refreshes state")
        let direct = try await core.client().newTopic(bot: "b2")
        XCTAssertTrue(direct); XCTAssertEqual(core.recorded("/api/agents/topic")[1].json["botId"] as? String, "b2")
    }

    func testNewTopicNotMarkedAndMissingFields() async throws {
        let (_, store) = await loaded { _ in .json(["marked": false]) }
        let notMarked = try await store.startNewTopic(botID: "b1")
        XCTAssertFalse(notMarked)
        let (core, lenient) = await loaded { _ in .json(["ok": true]) }
        let absent = try await lenient.startNewTopic(botID: "b1")
        XCTAssertFalse(absent, "a response without `marked` counts as not marked")
        XCTAssertEqual(core.recorded("/api/agents/topic").count, 1)
    }

    func testNewTopicSurfacesCoreErrorAndUnknownAgent() async throws {
        let (core, busy) = await loaded { r in r.path == "/api/agents/topic" ? .json(["error": "请等待当前任务结束后再开启新话题"], status: 400) : .json(["ok": true]) }
        do { _ = try await busy.startNewTopic(botID: "b1"); XCTFail("expected Core's refusal") }
        catch let e as CoreError { XCTAssertEqual(e.message, "请等待当前任务结束后再开启新话题"); XCTAssertEqual(e.status, 400) }
        XCTAssertEqual(core.recorded("/api/agents/topic").count, 1)
        let (core2, store) = await loaded()
        do { _ = try await store.startNewTopic(botID: "nope"); XCTFail("expected unknown agent") } catch is CoreError {}
        XCTAssertTrue(core2.recorded("/api/agents/topic").isEmpty, "nothing is sent for an unknown agent")
    }

    func testDeleteRoutineUsesConfirmedVersionAndRefreshes() async throws {
        let (core, store) = await loaded()
        let snapshot = Routine(row: ["id": "r1", "version": 6])
        let before = core.recorded("/api/state").count
        try await store.deleteRoutine(snapshot)
        let request = try XCTUnwrap(core.recorded("/api/routines/delete").first)
        XCTAssertEqual(request.method, "POST")
        XCTAssertEqual(request.json["id"] as? String, "r1")
        XCTAssertEqual(request.json["version"] as? Int, 6, "must not silently replace the confirmed version with state version 7")
        XCTAssertEqual(request.json.count, 2)
        XCTAssertGreaterThan(core.recorded("/api/state").count, before)
        XCTAssertTrue(core.recorded("/api/routines/run").isEmpty)
        XCTAssertTrue(core.recorded("/api/cancel").isEmpty, "deleting a plan must not cancel its running task from the client")
    }

    func testDeleteRoutineSurfacesConflictAndMissingErrors() async throws {
        for status in [409, 404] {
            let (core, store) = await loaded { r in
                r.path == "/api/routines/delete" ? .json(["error": "任务已变化，请刷新"], status: status) : .json(["ok": true])
            }
            do { try await store.deleteRoutine(Routine(row: ["id": "r1", "version": 6])); XCTFail("expected refusal") }
            catch let error as CoreError { XCTAssertEqual(error.status, status); XCTAssertEqual(error.message, "任务已变化，请刷新") }
            XCTAssertEqual(core.recorded("/api/routines/delete").count, 1, "never retry a delete with a substituted version")
        }
    }

    func testCloseRoutineDoesNotRunOrCancelExistingTask() async throws {
        let (core, store) = await loaded()
        try await store.setRoutineEnabled(Routine(row: ["id": "r1", "version": 7]), enabled: false)
        let request = try XCTUnwrap(core.recorded("/api/routines/toggle").first)
        XCTAssertEqual(request.json["enabled"] as? Bool, false)
        XCTAssertTrue(core.recorded("/api/routines/run").isEmpty)
        XCTAssertTrue(core.recorded("/api/cancel").isEmpty)
    }

    // MARK: DTOs

    func testDecodesFullState() async throws {
        let (_, store) = await loaded()
        let s = try XCTUnwrap(store.state)
        let b = s.bots[0]
        XCTAssertEqual([b.version, b.policyVersion, b.appearanceVersion], [3, 5, 4])
        XCTAssertEqual(b.policyTools, ["memory.search", "device.exec"]); XCTAssertEqual(b.expertise, ["写作", "检索"])
        XCTAssertEqual(b.appearanceJSON, "{\"kind\":\"plush\",\"id\":\"green\"}"); XCTAssertEqual(s.bots[1].policyTools, [])
        XCTAssertEqual(s.routines.map(\.label), ["每天 09:00 · Asia/Shanghai", "每 30 分钟", "一次性任务"])
        XCTAssertEqual(s.routines[0].version, 7); XCTAssertTrue(s.routines[0].enabled); XCTAssertFalse(s.routines[1].enabled); XCTAssertNil(s.routines[1].nextDueAt)
        XCTAssertEqual(s.occurrences[0].statusText, "已完成"); XCTAssertEqual(s.occurrences(botID: "b1").count, 1)
        let c = s.connectors[0]
        XCTAssertEqual(c.version, 6); XCTAssertTrue(c.hasToken); XCTAssertEqual(c.tools.map(\.name), ["echo", "q"])
        XCTAssertEqual(c.tools[1].displayDescription, "服务未提供工具说明"); XCTAssertEqual(c.grant(for: "b1")?.tools, ["echo"])
        XCTAssertEqual(c.subtitle, "2 个工具"); XCTAssertEqual(c.statusChip, "连接测试通过"); XCTAssertNil(c.error)
        XCTAssertEqual(s.connectors(grantedTo: "b1").count, 1); XCTAssertEqual(s.connectors(grantedTo: "b2").count, 1); XCTAssertEqual(s.enabledConnectorCount, 1)
        XCTAssertEqual(s.devices.map(\.online), [true, false]); XCTAssertEqual(s.devices[1].statusText, "已撤销"); XCTAssertEqual(s.boundDevices.count, 1)
        XCTAssertEqual(s.onlineDeviceCount, 1); XCTAssertTrue(s.isHost(s.devices[0]))
        XCTAssertEqual(s.memories(botID: "b1").map(\.id), ["m1", "m2"]); XCTAssertEqual(s.memories[1].scopeLabel, "所有 Agent 共享")
        XCTAssertEqual(s.journal(botID: "b1")[0].result, "结果"); XCTAssertEqual(s.usage(botID: "b1").inputTokens, 1200); XCTAssertEqual(s.usage(botID: "zz").calls, 0)
        XCTAssertEqual(s.config?.defaultModel, "m"); XCTAssertEqual(s.config?.providerID, "openai")
        XCTAssertEqual(s.node?.unknownCalls.first?.version, 9); XCTAssertEqual(s.node?.root, "/tmp/r"); XCTAssertFalse(s.node?.hosted ?? true)
        XCTAssertEqual(s.node?.summary, "连接状态：ready · 终端可用 · 窗口控制暂不支持")
        XCTAssertEqual(s.memoryEngine?.footnote, "Hindsight 语义记忆已连接。 2 项待同步。 部分记忆正在清理或更新，旧的派生结果已暂停读取。")
        XCTAssertEqual(s.memoryPlugin?.statusLabel, "已连接"); XCTAssertEqual(s.memoryPlugin?.providers.first?.protocolName, "HTTP API v1 · 0.10.3"); XCTAssertTrue(s.memoryPlugin?.restartRequired ?? false)
        XCTAssertEqual(s.hostDeviceID, "d1"); XCTAssertEqual(s.address, "http://127.0.0.1:1"); XCTAssertEqual(s.dataDir, "/data"); XCTAssertEqual(s.runtime, "Pi 1.0.4"); XCTAssertTrue(s.lanEnabled)
        XCTAssertEqual(s.directory.count, 1); XCTAssertEqual(s.delegations[0].receiverBotID, "b2")
    }

    func testStateWithoutOptionalFieldsDecodes() async throws {
        let core = StubCore(); core.handle { _ in .json(stateJSON()) }
        let store = makeStore(core); await store.refresh()
        let s = try XCTUnwrap(store.state)
        XCTAssertNil(s.config); XCTAssertNil(s.node); XCTAssertNil(s.memoryPlugin); XCTAssertTrue(s.connectors.isEmpty); XCTAssertEqual(s.bots[0].version, 1)
    }

    func testPeersAwaitingApproval() {
        var s = WorkspaceState(sync: SyncIdentity(cursor: 1, privacyEpoch: 0, coreId: "c", bootId: "b"))
        s.tasks = [AgentTask(row: ["id": .string("t1"), "bot_id": .string("b1"), "origin": "owner", "status": .string("running"), "ended_at": .null])]
        s.delegations = [Delegation(row: ["parent_task_id": .string("t1"), "receiver_bot_id": .string("b2"), "child_task_id": .string("t2")])]
        s.approvals = [Approval(row: ["id": .string("a"), "task_id": .string("t2"), "bot_id": .string("b2")])]
        XCTAssertEqual(s.peersAwaitingApproval(for: "b1"), ["b2"])
    }

    func testPreviewAndLabels() {
        let tool = PreviewItem(row: ["kind": "tool", "id": "c1", "title": "device.read", "status": "succeeded", "arguments": "{\"a\":1}", "content": "x", "createdAt": 1_760_000_000_000])
        XCTAssertEqual(tool.displayTitle, "读取设备文件"); XCTAssertTrue(tool.subtitle.hasPrefix("已完成 · "))
        let file = PreviewItem(row: ["kind": "file", "path": "a/b.md", "title": "b.md", "exists": true, "size": 12, "content": "hi"])
        XCTAssertEqual(file.subtitle, "a/b.md · 12 B")
        XCTAssertEqual(PreviewItem.fallback(step: ToolStep(row: ["id": "s", "tool_name": "x", "status": "failed", "preview": ""])).content, "暂无输出内容")
        for path in ["src/App.TSX", "a\\b.json", "代码/Main.JAVA", "C:\\项目 示例\\main.go",
                     "/etc/nginx/nginx.conf", "Dockerfile.prod", "go.mod", ".env.local", "CMakeLists.txt"] {
            XCTAssertTrue(FilePathMatcher.isFilePath(path), path)
        }
        for text in ["run it.md", "x.exe", "https://example.com/demo.go", "foo.ts\n"] {
            XCTAssertFalse(FilePathMatcher.isFilePath(text), text)
        }
        XCTAssertEqual(Set(PolicyCatalog.uiOrder.map(\.id)), Set(PolicyCatalog.serverOrder).subtracting(["skill.list", "skill.read"]))
        XCTAssertEqual(PolicyCatalog.orderedTools(["future.action", "attachment.read", "device.exec"]), ["device.exec", "attachment.read", "future.action"])
        XCTAssertEqual(ToolLabels.label(for: "skill.create"), "创建自定义技能")
        XCTAssertEqual(ToolLabels.phrase(for: "skill.delete"), "正在删除自定义技能")
        XCTAssertEqual(PolicyCatalog.label(for: "device.exec"), "执行设备终端命令")
        XCTAssertEqual(MemoryLabels.sourceClass("peer_reported"), "同伴转述"); XCTAssertEqual(MemoryLabels.sourceClass("other"), "other")
    }

    func testTimeFormats() {
        let tz = TimeZone(identifier: "Asia/Shanghai")!
        var cal = Calendar(identifier: .gregorian); cal.timeZone = tz
        let t = cal.date(from: DateComponents(year: 2026, month: 3, day: 7, hour: 9, minute: 5))!
        XCTAssertEqual(TimeFormat.formatTime(t, timeZone: tz), "3/7 09:05")
        let now = t.addingTimeInterval(3600)
        XCTAssertEqual(TimeFormat.formatShortTime(t, now: now, timeZone: tz), "09:05")
        XCTAssertEqual(TimeFormat.formatShortTime(t, now: now.addingTimeInterval(2 * 86400), timeZone: tz), "3/7")
        XCTAssertEqual(TimeFormat.dayLabel(t, now: now, timeZone: tz), "今天")
        XCTAssertEqual(TimeFormat.dayLabel(t, now: now.addingTimeInterval(86400), timeZone: tz), "昨天")
        XCTAssertEqual(TimeFormat.dayLabel(t, now: now.addingTimeInterval(5 * 86400), timeZone: tz), "3月7日")
    }

    // MARK: Requests

    func testAgentCalls() async throws {
        let (core, store) = await loaded { r in r.path == "/api/bots" ? .json(["id": "new1"]) : .json(["ok": true]) }
        let id = try await store.createAgent(name: "新", instructions: "说明")
        XCTAssertEqual(id, "new1"); XCTAssertEqual(core.recorded("/api/bots")[0].json["name"] as? String, "新"); XCTAssertEqual(core.recorded("/api/bots")[0].method, "POST")
        XCTAssertNil(core.recorded("/api/bots")[0].json["appearance"])
        try await store.createAgent(name: "头像", appearance: .plush(.iris))
        XCTAssertEqual(core.recorded("/api/bots")[1].json["appearance"] as? [String: String], ["kind": "plush", "id": "iris"])
        try await store.updateIdentity(botID: "b1", name: "改名", instructions: "新说明")
        var j = core.recorded("/api/bots/update")[0].json
        XCTAssertEqual(j["id"] as? String, "b1"); XCTAssertEqual(j["version"] as? Int, 3); XCTAssertEqual(j["name"] as? String, "改名"); XCTAssertNil(j["expertise"])
        try await store.updateIdentity(botID: "b1", name: "n", instructions: "", expertise: ["a"])
        j = core.recorded("/api/bots/update")[1].json; XCTAssertEqual(j["expertise"] as? [String], ["a"])
        try await store.updateAppearance(botID: "b1", .plush(.petal))
        j = core.recorded("/api/bots/appearance")[0].json
        XCTAssertEqual(j["version"] as? Int, 4); XCTAssertEqual((j["appearance"] as? [String: String]), ["kind": "plush", "id": "petal"])
        try await store.updateAppearance(botID: "b2", .plush(.blue))
        j = core.recorded("/api/bots/appearance")[1].json
        XCTAssertEqual(j["version"] as? Int, 0); XCTAssertEqual((j["appearance"] as? [String: String]), ["kind": "plush", "id": "blue"])
        try await store.updateAppearance(botID: "b2", .custom("avatar_12345678"))
        j = core.recorded("/api/bots/appearance")[2].json
        XCTAssertEqual((j["appearance"] as? [String: String]), ["kind": "custom", "id": "avatar_12345678"])
        try await store.updatePolicy(botID: "b1", tools: ["memory.search"])
        j = core.recorded("/api/bots/policy")[0].json; XCTAssertEqual(j["version"] as? Int, 5); XCTAssertEqual(j["tools"] as? [String], ["memory.search"])
        try await store.archiveAgent(botID: "b1")
        j = core.recorded("/api/bots/archive")[0].json; XCTAssertEqual(j["version"] as? Int, 3); XCTAssertEqual(j["id"] as? String, "b1")
        try await store.resumeTask("t9"); XCTAssertEqual(core.recorded("/api/resume")[0].json["taskId"] as? String, "t9")
        XCTAssertGreaterThan(core.recorded("/api/state").count, 6, "every mutation refreshes")
        do { try await store.updatePolicy(botID: "gone", tools: []); XCTFail() } catch let e as CoreError { XCTAssertEqual(e.message, "Agent 不存在") }
    }

    func testRoutineBodies() async throws {
        let (core, store) = await loaded { r in r.path == "/api/routines" ? .json(["id": "r9"]) : .json(["ok": true]) }
        let rid = try await store.saveRoutine(botID: "b1", name: "A", prompt: "P", schedule: .daily(localTime: "08:30"), timeZone: "Asia/Shanghai")
        XCTAssertEqual(rid, "r9")
        var j = core.recorded("/api/routines")[0].json
        XCTAssertEqual(j["scheduleKind"] as? String, "daily"); XCTAssertEqual(j["localTime"] as? String, "08:30"); XCTAssertEqual(j["botId"] as? String, "b1")
        XCTAssertNil(j["id"]); XCTAssertNil(j["version"]); XCTAssertNil(j["intervalMinutes"]); XCTAssertNil(j["runAt"]); XCTAssertEqual(j["timeZone"] as? String, "Asia/Shanghai")
        let existing = try XCTUnwrap(store.state?.routines.first { $0.id == "r2" })
        _ = try await store.saveRoutine(botID: "b1", existing: existing, name: "A", prompt: "P", schedule: .interval(minutes: 45))
        j = core.recorded("/api/routines")[1].json
        XCTAssertEqual(j["id"] as? String, "r2"); XCTAssertEqual(j["version"] as? Int, 2); XCTAssertEqual(j["intervalMinutes"] as? Int, 45); XCTAssertNil(j["localTime"])
        _ = try await store.saveRoutine(botID: "b1", name: "A", prompt: "P", schedule: .once(at: Date(timeIntervalSince1970: 1_800_000_000.5)))
        j = core.recorded("/api/routines")[2].json; XCTAssertEqual(j["scheduleKind"] as? String, "once"); XCTAssertEqual(j["runAt"] as? Int, 1_800_000_000_500)
        try await store.setRoutineEnabled(existing, enabled: true)
        j = core.recorded("/api/routines/toggle")[0].json; XCTAssertEqual(j["version"] as? Int, 2); XCTAssertEqual(j["enabled"] as? Bool, true)
        try await store.runRoutine(existing, clientID: "cid-1")
        j = core.recorded("/api/routines/run")[0].json; XCTAssertEqual(j["clientId"] as? String, "cid-1"); XCTAssertNil(j["version"])
    }

    func testRoutineEditKeepsOriginalVersionAndCategory() async throws {
        let (core, store) = await loaded { r in
            r.path == "/api/routines" ? .json(["error": "计划已变化，请刷新"], status: 409) : .json(["ok": true])
        }
        // State has version 7; the open editor still owns version 6.
        let original = Routine(row: ["id": "r1", "version": 6, "schedule_kind": "once", "next_due_at": 1_900_000_000_000])
        do {
            _ = try await store.saveRoutine(botID: "b1", existing: original, name: "edited", prompt: "P", schedule: .once(at: try XCTUnwrap(original.runAt)), taskKind: .action)
            XCTFail("expected stale edit rejection")
        } catch let e as CoreError { XCTAssertEqual(e.status, 409); XCTAssertEqual(e.message, "计划已变化，请刷新") }
        let request = try XCTUnwrap(core.recorded("/api/routines").last)
        XCTAssertEqual(request.json["version"] as? Int, 6)
        XCTAssertEqual(request.json["taskKind"] as? String, "action")
        XCTAssertEqual(request.json["runAt"] as? Int, 1_900_000_000_000)
    }

    func testRoutineDefaultsOriginalTimeAndIntervalBoundary() async throws {
        for (schedule, category) in [("once", RoutineTaskKind.reminder), ("interval", .monitor), ("daily", .report)] {
            XCTAssertEqual(Routine(row: ["schedule_kind": .string(schedule)]).taskKind, category)
        }
        let completed = Routine(row: ["run_at": 1_800_000_000_000, "next_due_at": .null])
        XCTAssertEqual(completed.runAt, Date(timeIntervalSince1970: 1_800_000_000))
        let both = Routine(row: ["run_at": 1_800_000_000_000, "next_due_at": 1_900_000_000_000])
        XCTAssertEqual(both.runAt, completed.runAt)
        let (core, store) = await loaded { _ in .json(["id": "r9"]) }
        do { _ = try await store.saveRoutine(botID: "b1", name: "A", prompt: "P", schedule: .interval(minutes: 4)); XCTFail() }
        catch let e as CoreError { XCTAssertEqual(e.message, "间隔须为 5 分钟至 365 天") }
        XCTAssertTrue(core.recorded("/api/routines").isEmpty)
        _ = try await store.saveRoutine(botID: "b1", name: "A", prompt: "P", schedule: .interval(minutes: 5))
        XCTAssertEqual(core.recorded("/api/routines")[0].json["intervalMinutes"] as? Int, 5)
        XCTAssertNil(core.recorded("/api/routines")[0].json["taskKind"], "nil preserves the server default")
    }

    func testCompletedOnceEditKeepsPastTimeWithoutReenabling() async throws {
        let now = Date(timeIntervalSince1970: 1_900_000_000)
        let past = Date(timeIntervalSince1970: 1_800_000_000)
        let completed = Routine(row: ["id": "completed", "schedule_kind": "once", "run_at": 1_800_000_000_000, "next_due_at": .null, "enabled": false, "version": 4])
        XCTAssertTrue(RoutineSchedule.acceptsOnceDate(past, existing: completed, now: now))
        XCTAssertFalse(RoutineSchedule.acceptsOnceDate(past.addingTimeInterval(60), existing: completed, now: now))
        XCTAssertFalse(RoutineSchedule.acceptsOnceDate(past, existing: nil, now: now))
        XCTAssertFalse(RoutineSchedule.acceptsOnceDate(past, existing: Routine(row: ["schedule_kind": "daily", "next_due_at": 1_800_000_000_000]), now: now))
        XCTAssertTrue(RoutineSchedule.acceptsOnceDate(now.addingTimeInterval(60), existing: nil, now: now))
        let legacy = Routine(row: ["schedule_kind": "once", "next_due_at": 1_800_000_000_000])
        XCTAssertTrue(RoutineSchedule.acceptsOnceDate(past, existing: legacy, now: now))
        let (core, store) = await loaded { _ in .json(["id": "completed"]) }
        _ = try await store.saveRoutine(botID: "b1", existing: completed, name: "重命名", prompt: "原任务", schedule: .once(at: past))
        let json = try XCTUnwrap(core.recorded("/api/routines").first).json
        XCTAssertEqual(json["runAt"] as? Int, 1_800_000_000_000)
        XCTAssertEqual(json["version"] as? Int, 4)
        XCTAssertNil(json["enabled"], "An edit must leave the stored disabled state under Core's control")
        XCTAssertTrue(core.recorded("/api/routines/toggle").isEmpty)
        XCTAssertTrue(core.recorded("/api/routines/run").isEmpty)
    }

    func testRoutineDetailRefreshAndNullTask() async throws {
        let (core, store) = await loaded { r in
            if r.path == "/api/routines/occurrence" {
                return .json(["occurrence": ["id": "o&1", "name": "巡检", "prompt": "检查", "status": "running", "task_kind": "monitor", "task_status": "awaiting_approval", "scheduled_at": 1_800_000_000_000],
                              "task": ["id": "routine-task", "status": "awaiting_approval", "origin": "routine", "result_summary": "等待批准"],
                              "messages": [["id": "m1", "role": "assistant", "content": "正在检查", "created_at": 1_800_000_000_000]],
                              "steps": [["id": "call1", "tool_name": "device.exec", "status": "awaiting_approval", "summary": "device.exec", "preview": "", "created_at": 1_800_000_000_000]], "streaming": "部分输出"])
            }
            return .json(["ok": true])
        }
        let detail = try await store.routineOccurrence(id: "o&1")
        XCTAssertEqual(core.recorded("/api/routines/occurrence")[0].query, "id=o%261")
        XCTAssertEqual(detail.status, "awaiting_approval"); XCTAssertEqual(detail.occurrence.statusText, "等你批准")
        XCTAssertEqual(detail.messages.first?.content, "正在检查"); XCTAssertEqual(detail.steps.first?.id, "call1")
        XCTAssertEqual(detail.streaming, "部分输出"); XCTAssertEqual(detail.occurrence.taskKind, .monitor)
        core.handle { _ in .json(["occurrence": ["id": "o&1", "status": "skipped", "reason": "已有任务运行"], "task": NSNull(), "messages": [], "steps": [], "streaming": ""]) }
        let refreshed = try await store.routineOccurrence(id: "o&1")
        XCTAssertNil(refreshed.task); XCTAssertEqual(refreshed.status, "skipped")
        XCTAssertEqual(refreshed.occurrence.statusText, "已跳过"); XCTAssertEqual(refreshed.occurrence.reason, "已有任务运行")
        XCTAssertTrue(refreshed.messages.isEmpty); XCTAssertTrue(refreshed.steps.isEmpty)
        core.handle { _ in .json(["error": "执行记录不存在"], status: 404) }
        do { _ = try await store.routineOccurrence(id: "missing"); XCTFail() }
        catch let e as CoreError { XCTAssertEqual(e.status, 404); XCTAssertEqual(e.message, "执行记录不存在") }
    }

    func testRoutineStatusPrecedenceAndMainTaskIsolation() {
        for status in RoutineOccurrence.activeTaskStatuses {
            let run = RoutineOccurrence(row: ["status": "running", "task_status": .string(status)])
            XCTAssertEqual(run.displayStatus, status)
        }
        for status in ["succeeded", "failed", "cancelled"] {
            let occurrence = RoutineOccurrence(row: ["status": "running", "task_status": .string(status)])
            XCTAssertEqual(occurrence.displayStatus, status, "Task completion is visible before the occurrence tick")
            let detail = RoutineOccurrenceDetail(occurrence: RoutineOccurrence(row: ["status": "running", "task_status": "queued"]),
                                                 task: AgentTask(row: ["status": .string(status)]), messages: [], steps: [], streaming: "")
            XCTAssertEqual(detail.status, status)
        }
        XCTAssertEqual(RoutineOccurrence(row: ["status": "failed", "task_status": "succeeded"]).displayStatus, "succeeded")
        for taskStatus in ["running", "succeeded", ""] {
            let skipped = RoutineOccurrence(row: ["status": "skipped", "task_status": .string(taskStatus)])
            XCTAssertEqual(skipped.displayStatus, "skipped")
            let detail = RoutineOccurrenceDetail(occurrence: skipped, task: AgentTask(row: ["status": .string(taskStatus)]), messages: [], steps: [], streaming: "")
            XCTAssertEqual(detail.status, "skipped")
        }
        let fallback = RoutineOccurrence(row: ["status": "running", "task_status": "paused"])
        XCTAssertEqual(RoutineOccurrenceDetail(occurrence: fallback, task: nil, messages: [], steps: [], streaming: "").status, "paused")
        XCTAssertEqual(RoutineOccurrenceDetail(occurrence: fallback, task: AgentTask(row: [:]), messages: [], steps: [], streaming: "").status, "paused")
        XCTAssertEqual(RoutineOccurrence(row: ["status": "pending", "task_status": ""]).displayStatus, "pending")
        XCTAssertEqual(RoutineOccurrence(row: ["status": "pending"]).displayStatus, "pending")
        let routine = AgentTask(row: ["id": "routine", "bot_id": "b1", "origin": "routine", "status": "running", "ended_at": .null])
        let main = AgentTask(row: ["id": "main", "bot_id": "b1", "origin": "owner", "status": "running", "ended_at": .null])
        // A background job's round and a delegated child (no inbox link, so no origin) are not the chat's work either.
        let job = AgentTask(row: ["id": "job", "bot_id": "b1", "origin": "job", "status": "running", "ended_at": .null])
        let child = AgentTask(row: ["id": "child", "bot_id": "b1", "origin": .null, "status": "running", "ended_at": .null])
        let state = WorkspaceState(sync: SyncIdentity(cursor: 1, privacyEpoch: 0, coreId: "c", bootId: "b"), tasks: [routine, job, child, main])
        XCTAssertEqual(state.unfinishedTask(botID: "b1")?.id, "main")
        XCTAssertEqual(state.unfinishedTasks(botID: "b1").map(\.id), ["main"])
    }

    func testBackgroundJobCalls() async throws {
        var state = fullState
        state["tasks"] = [["id": "job-task", "bot_id": "b1", "origin": "job", "status": "running", "ended_at": NSNull()]]
        state["jobs"] = [
            ["id": "j1", "botId": "b1", "title": "写周报", "stage": "review", "taskId": "job-task", "todoId": "todo-1", "todoVersion": 7, "todoStatus": "review", "progress": NSNull(),
             "latestReport": ["id": "r1", "state": "ready", "summary": "周报已写好", "question": NSNull(), "messageId": "m9", "createdAt": 2], "createdAt": 1, "endedAt": NSNull()],
            ["id": "j2", "botId": "b1", "title": "导出报告", "stage": "running", "taskId": "t3", "todoId": NSNull(), "todoVersion": NSNull(), "progress": "已导出一半", "latestReport": NSNull(), "createdAt": 3, "endedAt": NSNull()],
            ["id": "j3", "botId": "b1", "title": "旧任务", "stage": "done", "createdAt": 0, "endedAt": 5],
        ]
        let snapshot = state
        let core = StubCore()
        core.handle { r in
            switch r.path {
            case "/api/state": .json(snapshot)
            case "/api/jobs/detail": .json(["job": (snapshot["jobs"] as! [[String: Any]])[0], "task": NSNull(), "tasks": [], "messages": [["id": "m1", "role": "user", "content": "任务书"]],
                                             "steps": [], "reports": [["id": "r1", "state": "ready", "summary": "周报已写好", "created_at": 2]], "streaming": ""])
            default: .json(["ok": true])
            }
        }
        let store = makeStore(core); await store.refresh()
        let s = try XCTUnwrap(store.state)
        XCTAssertNil(s.unfinishedTask(botID: "b1"), "a job's round is not the chat's work")
        XCTAssertEqual(s.openJobs(botID: "b1").map(\.id), ["j1", "j2"])
        XCTAssertEqual(s.workingPhrase(botID: "b1"), "后台任务：导出报告")
        let job = try XCTUnwrap(s.job("j1"))
        XCTAssertEqual(job.stageText, "待验收"); XCTAssertEqual(job.latestReport?.messageID, "m9"); XCTAssertFalse(job.isStoppable)
        XCTAssertTrue(try XCTUnwrap(s.job("j2")).isStoppable); XCTAssertFalse(try XCTUnwrap(s.job("j3")).isOpen)
        // A failed job stays open for retry/inspection, but is not stoppable once already failed.
        let failed = Job(row: ["id": "jf", "botId": "b1", "title": "失败", "stage": "failed", "endedAt": .null])
        XCTAssertTrue(failed.isOpen); XCTAssertFalse(failed.isStoppable)
        try await store.acceptJob(job)
        var j = core.recorded("/api/todos/action")[0].json
        XCTAssertEqual(j["id"] as? String, "todo-1"); XCTAssertEqual(j["version"] as? Int, 7); XCTAssertEqual(j["action"] as? String, "complete"); XCTAssertNil(j["feedback"])
        try await store.reviseJob(job, feedback: "加上风险")
        j = core.recorded("/api/todos/action")[1].json
        XCTAssertEqual(j["action"] as? String, "start"); XCTAssertEqual(j["feedback"] as? String, "加上风险"); XCTAssertEqual(j["version"] as? Int, 7); XCTAssertNotNil(j["clientId"])
        try await store.stopJob("j2")
        XCTAssertEqual(core.recorded("/api/jobs/stop")[0].json as NSDictionary, ["jobId": "j2"])
        try await store.stopAll(botID: "b1")
        XCTAssertEqual(core.recorded("/api/agents/stop-all")[0].json as NSDictionary, ["botId": "b1"])
        let detail = try await store.jobDetail(id: "j1")
        XCTAssertEqual(core.recorded("/api/jobs/detail")[0].query, "id=j1")
        XCTAssertEqual(detail.job.title, "写周报"); XCTAssertEqual(detail.reports.first?.summary, "周报已写好"); XCTAssertEqual(detail.messages.first?.content, "任务书")
        do { try await store.acceptJob(try XCTUnwrap(s.job("j2"))); XCTFail("a job without a todo cannot be accepted") } catch let e as CoreError { XCTAssertEqual(e.message, "这项后台任务没有待办") }
    }

    func testConnectorCalls() async throws {
        let (core, store) = await loaded { r in
            switch r.path { case "/api/connectors/save": .json(["id": "c9"]); case "/api/connectors/test": .json(["ok": true, "count": 2]); default: .json(["ok": true]) }
        }
        let new = try await store.saveConnector(name: "N", url: "http://127.0.0.1:1/mcp", transport: "sse", token: "")
        XCTAssertEqual(new, "c9")
        var j = core.recorded("/api/connectors/save")[0].json
        XCTAssertEqual(j["token"] as? String, ""); XCTAssertEqual(j["enabled"] as? Bool, true); XCTAssertEqual(j["transport"] as? String, "sse"); XCTAssertNil(j["id"]); XCTAssertNil(j["clearToken"])
        let c = store.state!.connectors[0]
        _ = try await store.saveConnector(existing: c, name: "团队库", url: c.url, transport: "http", token: "", clearToken: true)
        j = core.recorded("/api/connectors/save")[1].json
        XCTAssertEqual(j["id"] as? String, "c1"); XCTAssertEqual(j["version"] as? Int, 6); XCTAssertEqual(j["clearToken"] as? Bool, true)
        let count = try await store.testConnector("c1"); XCTAssertEqual(count, 2)
        XCTAssertEqual(core.recorded("/api/connectors/test")[0].json["version"] as? Int, 6)
        try await store.setConnectorEnabled("c1", enabled: false)
        j = core.recorded("/api/connectors/toggle")[0].json; XCTAssertEqual(j["enabled"] as? Bool, false); XCTAssertEqual(j["version"] as? Int, 6)
        try await store.removeConnector("c1")
        j = core.recorded("/api/connectors/delete")[0].json; XCTAssertEqual(j["id"] as? String, "c1"); XCTAssertEqual(j["version"] as? Int, 6)
    }

    func testTestConnectorFailureStillRefreshes() async throws {
        let (core, store) = await loaded { r in r.path == "/api/connectors/test" ? .json(["error": "连接失败，请检查服务地址、认证信息及 MCP 工具目录。"], status: 400) : .json(["ok": true]) }
        let before = core.recorded("/api/state").count
        do { _ = try await store.testConnector("c1"); XCTFail() } catch let e as CoreError { XCTAssertEqual(e.message, "连接失败，请检查服务地址、认证信息及 MCP 工具目录。"); XCTAssertEqual(e.status, 400) }
        XCTAssertGreaterThan(core.recorded("/api/state").count, before)
    }

    func testDeviceNodeSettingsCalls() async throws {
        let (core, store) = await loaded { r in
            switch r.path {
            case "/api/devices": .json(["deviceId": "d9", "token": "tkn"])
            case "/api/node": .json(["status": "ready", "root": "/x"])
            case "/api/plugins/memory": .json(["provider": "hindsight", "enabled": true, "restartRequired": true, "providers": [], "status": "connecting"])
            case "/api/plugins/memory/test": .json(["ok": true, "provider": "hindsight"])
            default: .json(["ok": true])
            }
        }
        let pair = try await store.pairDevice(name: "手机"); XCTAssertEqual(pair.deviceID, "d9"); XCTAssertEqual(pair.token, "tkn")
        XCTAssertEqual(core.recorded("/api/devices")[0].json["name"] as? String, "手机")
        try await store.revokeDevice("d9"); XCTAssertEqual(core.recorded("/api/devices/revoke")[0].json["id"] as? String, "d9")
        let node = try await store.configureNode(root: "/x"); XCTAssertEqual(node.root, "/x"); XCTAssertEqual(core.recorded("/api/node")[0].json["root"] as? String, "/x")
        try await store.reconcileNodeCall("k1")
        let j = core.recorded("/api/node/reconcile")[0].json; XCTAssertEqual(j["callId"] as? String, "k1"); XCTAssertEqual(j["version"] as? Int, 9)
        do { try await store.reconcileNodeCall("nope"); XCTFail() } catch let e as CoreError { XCTAssertEqual(e.message, "调用状态已变化") }
        try await store.saveModel(provider: "anthropic", model: "m", endpoint: "https://api.anthropic.com", apiKey: "")
        var c = core.recorded("/api/config")[0].json; XCTAssertEqual(c["provider"] as? String, "anthropic"); XCTAssertNil(c["apiKey"])
        try await store.saveModel(provider: "openai", model: "m", endpoint: "e", apiKey: "k")
        c = core.recorded("/api/config")[1].json; XCTAssertEqual(c["apiKey"] as? String, "k")
        let plugin = try await store.saveMemoryPlugin(enabled: true, endpoint: "https://m.example", token: "t")
        XCTAssertTrue(plugin.restartRequired); XCTAssertEqual(plugin.statusLabel, "连接中")
        var p = core.recorded("/api/plugins/memory")[0].json
        XCTAssertEqual(p["provider"] as? String, "hindsight"); XCTAssertEqual(p["enabled"] as? Bool, true); XCTAssertEqual(p["endpoint"] as? String, "https://m.example"); XCTAssertEqual(p["token"] as? String, "t")
        _ = try await store.saveMemoryPlugin(enabled: false)
        p = core.recorded("/api/plugins/memory")[1].json; XCTAssertNil(p["endpoint"]); XCTAssertNil(p["token"])
        let provider = try await store.testMemoryPlugin(endpoint: "https://m.example"); XCTAssertEqual(provider, "hindsight")
        XCTAssertEqual(core.recorded("/api/plugins/memory/test")[0].json["enabled"] as? Bool, true)
    }

    func testModelCatalog() async throws {
        let (core, store) = await loaded { r in
            r.path == "/api/models/list" ? .json(["models": ["gpt-a", "gpt-b"], "hasMore": true]) : .json(["ok": true])
        }
        let catalog = try await store.listModels(provider: "openai", endpoint: "https://api.example/v1")
        XCTAssertEqual(catalog.models, ["gpt-a", "gpt-b"]); XCTAssertTrue(catalog.hasMore)
        let body = core.recorded("/api/models/list")[0].json
        XCTAssertEqual(body["provider"] as? String, "openai"); XCTAssertEqual(body["endpoint"] as? String, "https://api.example/v1"); XCTAssertEqual(body["apiKey"] as? String, "")
        XCTAssertTrue(core.recorded("/api/config").isEmpty, "listing must not save")
        let (_, old) = await loaded { r in r.path == "/api/models/list" ? .json(["error": "Not found"], status: 404) : .json(["ok": true]) }
        do { _ = try await old.listModels(provider: "openai", endpoint: "https://api.example/v1"); XCTFail() }
        catch let e as CoreError { XCTAssertEqual(e.message, "当前服务暂不支持获取模型列表，请手动填写模型 ID") }
    }

    func testMemoryCalls() async throws {
        let (core, store) = await loaded { r in
            switch r.path {
            case "/api/memory": .json(["documentId": "m9", "version": 5, "saved": true])
            case "/api/memory/recall": .json(["status": "available", "facts": [["ref": "r1", "refs": ["r1", "r2"], "scope": "workspace", "text": "事实", "sourceClass": "user_stated"]]])
            case "/api/memory/reflect": .json(["status": "available", "answers": [["scope": "bot", "text": "答案", "refs": ["r1"]]]])
            case "/api/memory/expand": .json(["ref": "r1", "sourceClass": "user_stated", "content": "原文", "contentHash": "h"])
            case "/api/memory/forget-preview": .json(["documents": ["a", "b"], "messages": ["m"], "tasks": [], "bots": ["b1", "gone"], "revision": "rev9", "sources": [], "banks": [], "hashes": [], "selectorHash": "s"])
            case "/api/memory/forget": .json(["id": "f", "status": "cleaning", "documents": 2, "messages": 1])
            case "/api/preview": .json(["kind": "file", "path": "a.md", "title": "a.md", "exists": true, "size": 3, "content": "abc"])
            default: .json(["ok": true])
            }
        }
        let saved = try await store.saveMemory(botID: "b1", title: "T", content: "C", scope: "workspace")
        XCTAssertEqual(saved.documentID, "m9"); XCTAssertEqual(saved.version, 5)
        var j = core.recorded("/api/memory")[0].json
        XCTAssertEqual(j["expectedVersion"] as? Int, 0); XCTAssertEqual(j["scope"] as? String, "workspace"); XCTAssertNil(j["documentId"])
        let shared = store.state!.memories[1]
        _ = try await store.saveMemory(botID: "b1", existing: shared, title: "T2", content: "C2", scope: "bot")
        j = core.recorded("/api/memory")[1].json
        XCTAssertEqual(j["documentId"] as? String, "m2"); XCTAssertEqual(j["expectedVersion"] as? Int, 1); XCTAssertEqual(j["scope"] as? String, "workspace"); XCTAssertEqual(j["botId"] as? String, "b1")
        _ = try await store.saveMemory(botID: "b1", existing: store.state!.memories[0], title: "T", content: "C")
        j = core.recorded("/api/memory")[2].json; XCTAssertEqual(j["expectedVersion"] as? Int, 4); XCTAssertEqual(j["scope"] as? String, "bot")
        try await store.deleteMemory(store.state!.memories[0])
        j = core.recorded("/api/memory/delete")[0].json; XCTAssertEqual(j["id"] as? String, "m1"); XCTAssertEqual(j["version"] as? Int, 4)

        let stateCalls = core.recorded("/api/state").count
        let recall = try await store.recallMemory(botID: "b1", query: "约束")
        XCTAssertEqual(recall.statusText, "检索完成"); XCTAssertEqual(recall.facts[0].caption, "共享 · 用户陈述"); XCTAssertEqual(recall.facts[0].refs, ["r1", "r2"])
        XCTAssertEqual(core.recorded("/api/memory/recall")[0].json["query"] as? String, "约束")
        let reflect = try await store.reflectMemory(botID: "b1", query: "总结")
        XCTAssertEqual(reflect.answers[0].caption, "私有记忆综合"); XCTAssertEqual(reflect.statusText, "综合完成")
        let expanded = try await store.expandMemory(botID: "b1", ref: "r1"); XCTAssertEqual(expanded.content, "原文")
        XCTAssertEqual(core.recorded("/api/memory/expand")[0].json["ref"] as? String, "r1")
        let preview = try await store.previewForget(botID: "b1", query: "q")
        XCTAssertEqual(preview.confirmationDetail(botNames: ["b1": "工作助手"]), "将清理 2 条记忆、1 条消息，并停止及清理 0 项相关工作。受影响的 Agent：工作助手、已归档 Agent。混合多个来源的回复会整条清理。")
        let wmOnlyPreview = ForgetPreview(row: [
            "documents": .array([]),
            "messages": .array([]),
            "tasks": .array([]),
            "bots": .array([]),
            "workspaceMemories": .array([.string("wm1"), .string("wm2")]),
            "revision": .string("rev-wm"),
        ])
        XCTAssertEqual(wmOnlyPreview.confirmationDetail(botNames: [:]), "将清理 2 条项目/工作区记忆、0 条消息，并停止及清理 0 项相关工作。受影响的 Agent：无。混合多个来源的回复会整条清理。")
        let kbOnlyPreview = ForgetPreview(row: [
            "documents": .array([]),
            "messages": .array([]),
            "tasks": .array([]),
            "bots": .array([]),
            "kbBooks": .array([.string("kb1")]),
            "revision": .string("rev-kb"),
        ])
        XCTAssertEqual(kbOnlyPreview.confirmationDetail(botNames: [:]), "将清理 1 本知识库、0 条消息，并停止及清理 0 项相关工作。受影响的 Agent：无。混合多个来源的回复会整条清理。")
        XCTAssertEqual(core.recorded("/api/state").count, stateCalls, "read-only calls do not refresh")
        let result = try await store.forget(botID: "b1", query: "q", preview: preview)
        XCTAssertEqual(result.statusText, "原文已清理，正在清理引擎派生记忆。完成前旧 bank 不可读取。")
        let f = core.recorded("/api/memory/forget")[0].json; XCTAssertEqual(f["revision"] as? String, "rev9"); XCTAssertEqual(f["query"] as? String, "q")
        let file = try await store.previewFile(path: "dir/a b.md"); XCTAssertEqual(file.content, "abc")
        XCTAssertEqual(core.recorded("/api/preview").last?.method, "GET"); XCTAssertTrue(core.recorded("/api/preview").last!.query.contains("path=dir/a%20b.md"))
        _ = try await store.previewTool(callID: "call 1"); XCTAssertTrue(core.recorded("/api/preview").last!.query.hasPrefix("callId="))
    }

    func testReflectUsesLongTimeout() throws {
        let core = StubCore().client()
        let r = try core.request("/api/memory/reflect", query: [], body: Data(), timeout: 130)
        XCTAssertEqual(r.timeoutInterval, 130)
    }

    // MARK: Errors

    func testErrorsPropagateAndSessionEnds() async throws {
        let (core, store) = await loaded { r in r.path == "/api/bots/archive" ? .json(["error": "请先停止并核对该 Agent 的未结束工作"], status: 400) : r.path == "/api/devices" ? .json(["error": "登录已失效，请重新登录"], status: 401) : .json(["ok": true]) }
        _ = core
        do { try await store.archiveAgent(botID: "b1"); XCTFail() } catch let e as CoreError { XCTAssertEqual(e.message, "请先停止并核对该 Agent 的未结束工作"); XCTAssertEqual(e.status, 400) }
        XCTAssertFalse(store.ended)
        var ended: SessionEnd?
        store.onSessionEnded = { ended = $0 }
        do { _ = try await store.pairDevice(name: "x"); XCTFail() } catch let e as CoreError { XCTAssertEqual(e.status, 401) }
        XCTAssertEqual(ended?.message, WorkspaceStore.expiredMessage); XCTAssertTrue(store.ended)
    }

    // MARK: Export

    func testExportTranscript() async throws {
        let core = StubCore()
        let tz = TimeZone(identifier: "UTC")!
        var cal = Calendar(identifier: .gregorian); cal.timeZone = tz
        let t0 = cal.date(from: DateComponents(year: 2026, month: 1, day: 5, hour: 9, minute: 7))!.timeIntervalSince1970 * 1000
        func msg(_ seq: Int, _ role: String, _ content: String, extra: [String: Any] = [:]) -> [String: Any] {
            ["id": "m\(seq)", "bot_id": "b1", "seq": seq, "role": role, "kind": "message", "content": content, "created_at": t0 + Double(seq) * 60_000].merging(extra) { $1 }
        }
        core.handle { r in
            switch r.path {
            case "/api/state": return .json(fullState)
            case "/api/agents/messages":
                return .json(["sync": syncJSON(), "hasMore": false, "streaming": [], "messages": [msg(1, "user", "你好"), msg(2, "assistant", "收到"), msg(3, "system", "开始"), msg(4, "peer", "报告", extra: ["a2a_peer_id": "b2"]), msg(5, "peer", "未知", extra: ["a2a_peer_id": "zz"])]])
            default: return .json(["ok": true])
            }
        }
        let store = makeStore(core)
        XCTAssertNil(store.exportTranscript(botID: "b1"))
        store.select("b1"); await store.refresh()
        let text = try XCTUnwrap(store.exportTranscript(botID: "b1", timeZone: tz))
        XCTAssertEqual(text, "[1/5 09:08] 我: 你好\n\n[1/5 09:09] 工作助手: 收到\n\n[1/5 09:10] 系统: 开始\n\n[1/5 09:11] 研究伙伴: 报告\n\n[1/5 09:12] 同伴 Agent: 未知")
    }

    // MARK: Preferences

    func testContactPreferencesPersist() {
        let suite = "nexbot.test.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!; defer { defaults.removePersistentDomain(forName: suite) }
        var prefs: ContactPreferences? = ContactPreferences(defaults: defaults)
        XCTAssertTrue(prefs!.motionEnabled); XCTAssertNil(prefs!.selectedAgentID); XCTAssertFalse(prefs!.isPinned("b1"))
        prefs!.togglePin("b2"); prefs!.togglePin("b1"); prefs!.togglePin("b2")
        prefs!.motionEnabled = false; prefs!.selectedAgentID = "b1"
        XCTAssertEqual(defaults.string(forKey: "nexbot.pinnedAgents"), "[\"b1\"]"); XCTAssertEqual(defaults.string(forKey: "nexbot.motion"), "0"); XCTAssertEqual(defaults.string(forKey: "nexbot.selectedAgent"), "b1")
        prefs = nil
        let again = ContactPreferences(defaults: defaults)
        XCTAssertEqual(again.pinnedIDs, ["b1"]); XCTAssertFalse(again.motionEnabled); XCTAssertEqual(again.selectedAgentID, "b1")
        let bots = [Bot(row: ["id": "b1", "name": "Alpha", "instructions": "写作"]), Bot(row: ["id": "b2", "name": "Beta", "instructions": "研究"])]
        let g = again.groups(of: bots); XCTAssertEqual(g.pinned.map(\.id), ["b1"]); XCTAssertEqual(g.rest.map(\.id), ["b2"])
        XCTAssertEqual(again.groups(of: bots, query: "研究").rest.map(\.id), ["b2"]); XCTAssertTrue(again.groups(of: bots, query: "研究").pinned.isEmpty)
    }
}
