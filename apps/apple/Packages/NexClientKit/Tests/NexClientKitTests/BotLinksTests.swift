import XCTest
@testable import NexClientKit

// Main Bot and Bot ↔ Agent session links (docs/design/main-bot-agent-link.md).
final class BotLinksTests: XCTestCase {
    private func decode<T: Decodable>(_ type: T.Type, _ object: Any) throws -> T {
        try JSONDecoder().decode(T.self, from: JSONSerialization.data(withJSONObject: object))
    }

    func testBotMainFlagProjectsAndNeedsYou() throws {
        let state: [String: Any] = [
            "sync": ["coreId": "c", "bootId": "b"],
            "bots": [
                ["id": "b1", "name": "总管", "is_main": 1, "projects": []],
                ["id": "b2", "name": "前端", "is_main": 0, "projects": [["id": "p1", "deviceId": "d1", "cwd": "/data/proj/nexbot", "label": "NexBot"]]],
                ["id": "b3", "name": "旧 Core"],
            ],
            "cliAgents": ["waiting": 1, "running": 0, "needsYou": 3],
        ]
        let decoded = try decode(WorkspaceState.self, state)
        XCTAssertEqual(decoded.bots.map(\.isMain), [true, false, false])
        XCTAssertEqual(decoded.bots[0].projects, [])
        XCTAssertEqual(decoded.bots[1].projects?.first?.cwd, "/data/proj/nexbot")
        XCTAssertEqual(decoded.bots[1].projects?.first?.title, "NexBot")
        XCTAssertNil(decoded.bots[2].projects, "older Cores and other accounts have no projects")
        XCTAssertEqual(decoded.cliAgents?.needsYou, 3)
        XCTAssertEqual(decoded.cliAgents?.badge, 3)
        let old = try decode(CliAgentsSummary.self, ["waiting": 2, "running": 1])
        XCTAssertNil(old.needsYou)
        XCTAssertEqual(old.badge, 2, "older Cores fall back to waiting")
    }

    func testLinksViewDecodesSessionsCandidatesAndGoneRows() throws {
        let links = try decode(BotLinks.self, [
            "projects": [["id": "p1", "botId": "b2", "deviceId": "d1", "cwd": "/data/proj/nexbot", "label": NSNull(), "deviceName": "开发机"]],
            "sessions": [
                ["key": "d1:claude:s1", "deviceId": "d1", "engine": "claude", "title": "修复登录页样式", "cwd": "/data/proj/nexbot", "state": "idle", "online": true,
                 "lastActivityAt": 1000, "origin": "project",
                 "dispatch": ["id": "x1", "title": "登录按钮改色", "status": "needs_user", "reworkCount": 0, "question": "hover 也改吗？"]],
                ["key": "d1:codex:s9", "deviceId": "d1", "engine": "codex", "title": "", "cwd": "", "state": "stopped", "online": false,
                 "lastActivityAt": 0, "origin": "linked", "dispatch": NSNull(), "gone": true],
            ],
            "candidates": [["key": "d1:claude:s3", "deviceId": "d1", "engine": "claude", "title": "调研", "cwd": "/data/proj/research", "state": "waiting", "online": true, "lastActivityAt": 5]],
            "devices": [["id": "d1", "name": "开发机", "online": true]],
        ])
        XCTAssertEqual(links.projects.first?.title, "nexbot", "no label: the folder name")
        XCTAssertEqual(links.projects.first?.deviceName, "开发机")
        XCTAssertEqual(links.sessions.count, 2)
        let first = links.sessions[0]
        XCTAssertEqual(first.origin, .project)
        XCTAssertEqual(first.origin?.isExplicit, false)
        XCTAssertEqual(first.dispatch?.status, .needsUser)
        XCTAssertEqual(first.dispatch?.label, "待你决定")
        XCTAssertEqual(first.dispatch?.question, "hover 也改吗？")
        XCTAssertFalse(first.gone)
        XCTAssertTrue(links.sessions[1].gone)
        XCTAssertNil(links.sessions[1].dispatch)
        XCTAssertNil(links.sessions[1].lastActivityAt)
        XCTAssertEqual(links.sessions[1].origin?.isExplicit, true)
        XCTAssertNil(links.candidates.first?.origin)
        XCTAssertEqual(links.devices.first?.name, "开发机")
    }

    func testDispatchLabels() {
        func label(_ status: String, _ rework: Int = 0) -> String? {
            BotDispatch(row: ["id": "x", "title": "t", "status": .string(status), "reworkCount": .number(Double(rework))])?.label
        }
        XCTAssertEqual(label("running"), "派活中")
        XCTAssertEqual(label("running", 1), "返工 1/2")
        XCTAssertEqual(label("reviewing"), "待验收")
        XCTAssertEqual(label("needs_user"), "待你决定")
        XCTAssertNil(label("accepted"))
        XCTAssertNil(label("cancelled"))
        XCTAssertNil(BotDispatch(row: ["id": "x", "status": "unknown"]))
        XCTAssertTrue(BotDispatch.Status.running.isOpen)
        XCTAssertTrue(BotDispatch.Status.reviewing.isOpen)
        XCTAssertTrue(BotDispatch.Status.needsUser.isOpen)
        XCTAssertFalse(BotDispatch.Status.accepted.isOpen)
        XCTAssertFalse(BotDispatch.Status.cancelled.isOpen)
    }

    func testFirstCreatedBotIdIgnoresMainPromotionOrder() {
        let newerMain = Bot(row: ["id": "b-main", "name": "总管", "is_main": .number(1), "created_at": .number(2000)])
        let olderFirst = Bot(row: ["id": "b-old", "name": "初始", "is_main": .number(0), "created_at": .number(1000)])
        XCTAssertEqual(Bot.firstCreatedID(in: [newerMain, olderFirst]), "b-old")
        let legacyA = Bot(row: ["id": "legacy-1", "name": "一"])
        let legacyB = Bot(row: ["id": "legacy-2", "name": "二"])
        XCTAssertEqual(Bot.firstCreatedID(in: [legacyA, legacyB]), "legacy-1")
        XCTAssertNil(Bot.firstCreatedID(in: []))
    }

    func testFirstCreatedBotIdBreaksEqualTimestampTiesByLexicographicalId() {
        let botA = Bot(row: ["id": "bot-a", "name": "甲", "is_main": .number(0), "created_at": .number(1000)])
        let botB = Bot(row: ["id": "bot-b", "name": "乙", "is_main": .number(1), "created_at": .number(1000)])
        let botC = Bot(row: ["id": "bot-0", "name": "丙", "is_main": .number(0), "created_at": .number(2000)])

        // Equal created_at: order-independent tie-breaker picks the lexicographically smaller id.
        XCTAssertEqual(Bot.firstCreatedID(in: [botA, botB]), "bot-a")
        XCTAssertEqual(Bot.firstCreatedID(in: [botB, botA]), "bot-a")
        // Later created_at does not beat an earlier created_at even if its id sorts earlier.
        XCTAssertEqual(Bot.firstCreatedID(in: [botC, botB, botA]), "bot-a")
        XCTAssertEqual(Bot.firstCreatedID(in: [botB, botC, botA]), "bot-a")
        XCTAssertEqual(Bot.firstCreatedID(in: [botA, botC, botB]), "bot-a")
    }

    func testProjectFolderCheckMatchesTheWeb() {
        XCTAssertEqual(BotProjectFolder.problem("data/proj"), "请填写绝对路径")
        XCTAssertEqual(BotProjectFolder.problem(""), "请填写绝对路径")
        XCTAssertEqual(BotProjectFolder.problem("/data/../etc"), "目录不能包含 . 或 .. 段")
        XCTAssertEqual(BotProjectFolder.problem("C:\\code\\.\\app"), "目录不能包含 . 或 .. 段")
        XCTAssertNil(BotProjectFolder.problem("/data/proj/nexbot"))
        XCTAssertNil(BotProjectFolder.problem("C:\\code\\app"))
        XCTAssertNil(BotProjectFolder.problem("\\\\nas\\code"))
        XCTAssertNil(BotProjectFolder.problem("/data/.config"), "a dotted name is not a dot segment")
    }

    func testEndpointsSendTheDocumentedBodies() async throws {
        let core = StubCore()
        core.handle { request in
            switch request.path {
            case "/api/bots/links": .json(["projects": [], "sessions": [], "candidates": [], "devices": []])
            case "/api/bots", "/api/bots/projects/add": .json(["id": "new-1"])
            default: .json(["ok": true])
            }
        }
        let client = core.client()
        _ = try await client.botLinks(botId: "b2")
        XCTAssertEqual(core.recorded("/api/bots/links").first?.query, "botId=b2")
        let mainID = try await client.createMainBot(name: "总管")
        XCTAssertEqual(mainID, "new-1")
        XCTAssertEqual(core.recorded("/api/bots").first?.json["main"] as? Bool, true)
        try await client.setMainBot(botId: "b2")
        XCTAssertEqual(core.recorded("/api/bots/main").first?.json["botId"] as? String, "b2")
        let projectID = try await client.addBotProject(botId: "b2", deviceId: "d1", cwd: " /data/proj/nexbot ", label: " ")
        XCTAssertEqual(projectID, "new-1")
        let add = core.recorded("/api/bots/projects/add").first?.json ?? [:]
        XCTAssertEqual(add["cwd"] as? String, "/data/proj/nexbot")
        XCTAssertNil(add["label"], "a blank label is left out")
        try await client.removeBotProject(id: "p1")
        XCTAssertEqual(core.recorded("/api/bots/projects/remove").first?.json["id"] as? String, "p1")
        try await client.linkBotSession(botId: "b1", key: "d1:claude:s1")
        XCTAssertEqual(core.recorded("/api/bots/sessions/link").first?.json["key"] as? String, "d1:claude:s1")
        try await client.unlinkBotSession(key: "d1:claude:s1")
        XCTAssertEqual(core.recorded("/api/bots/sessions/unlink").first?.json["key"] as? String, "d1:claude:s1")
        try await client.acceptBotDispatch(id: "disp-decide")
        XCTAssertEqual(core.recorded("/api/bots/dispatches/accept").first?.json["id"] as? String, "disp-decide")
        try await client.cancelBotDispatch(id: "disp-1")
        XCTAssertEqual(core.recorded("/api/bots/dispatches/cancel").first?.json["id"] as? String, "disp-1")
        try await client.cancelBotDispatch(key: "d1:claude:s1")
        XCTAssertEqual(core.recorded("/api/bots/dispatches/cancel").last?.json["key"] as? String, "d1:claude:s1")
    }

    func testSessionBadgeTitleAndDeviceHelpersMatchWeb() throws {
        let links = try decode(BotLinks.self, [
            "projects": [
                ["id": "p1", "deviceId": "d1", "cwd": "/Users/me/app", "label": "  主站  "],
                ["id": "p2", "deviceId": "d2", "cwd": "D:\\work\\tools\\", "label": "   "],
            ],
            "sessions": [
                ["key": "d1:claude:s1", "deviceId": "d1", "engine": "claude", "title": "修登录", "cwd": "/Users/me/app", "state": "idle", "online": true,
                 "origin": "linked", "dispatch": ["id": "x1", "title": "t", "status": "running", "reworkCount": 0]],
                ["key": "d1:claude:s2", "deviceId": "d1", "engine": "claude", "title": "补测试", "cwd": "/Users/me/app", "state": "idle", "online": true,
                 "origin": "linked", "dispatch": ["id": "x2", "title": "t", "status": "running", "reworkCount": 1]],
                ["key": "d1:claude:s3", "deviceId": "d1", "engine": "claude", "title": "改文案", "cwd": "/Users/me/app", "state": "idle", "online": true,
                 "origin": "linked", "dispatch": ["id": "x3", "title": "t", "status": "reviewing", "reworkCount": 0]],
                ["key": "d1:claude:s4", "deviceId": "d1", "engine": "claude", "title": "迁移", "cwd": "/Users/me/app", "state": "idle", "online": true,
                 "origin": "linked", "dispatch": ["id": "x4", "title": "t", "status": "needs_user", "reworkCount": 2, "question": " 要不要删旧表？ "]],
                ["key": "d1:claude:s5", "deviceId": "d1", "engine": "claude", "title": "已验收", "cwd": "/Users/me/app", "state": "waiting", "online": true,
                 "origin": "linked", "dispatch": ["id": "x5", "title": "t", "status": "accepted", "reworkCount": 0]],
                ["key": "d1:agy:s6", "deviceId": "d1", "engine": "agy", "title": "离线", "cwd": "/Users/me/app", "state": "running", "online": false,
                 "origin": "project"],
                ["key": "d1:codex:lost", "deviceId": "d1", "engine": "claude", "title": "", "cwd": "", "state": "running", "online": true,
                 "origin": "linked", "gone": true, "dispatch": ["id": "x6", "title": "t", "status": "running", "reworkCount": 0]],
            ],
            "candidates": [
                ["key": "d1:claude:c1", "deviceId": "d1", "engine": "claude", "title": "", "cwd": "/Users/me/other", "state": "idle", "online": true],
                ["key": "d2:zcode:c2", "deviceId": "d2", "engine": "zcode", "title": "", "cwd": "", "state": "stopped", "online": true],
            ],
            "devices": [["id": "d1", "name": "MacBook", "online": true]],
        ])

        XCTAssertEqual(links.projects.map(\.title), ["主站", "tools"])
        XCTAssertEqual(links.deviceName(for: links.projects[0]), "MacBook")
        XCTAssertEqual(links.deviceName(for: links.projects[1]), "d2")
        XCTAssertEqual(links.suggestedCwds(deviceId: "d1"), ["/Users/me/app", "/Users/me/other"])

        XCTAssertEqual(links.sessions[0].badge, BotSessionBadge(label: "派活中", tone: .running))
        XCTAssertEqual(links.sessions[1].badge, BotSessionBadge(label: "返工 1/2", tone: .running))
        XCTAssertEqual(links.sessions[2].badge, BotSessionBadge(label: "待验收", tone: .attention))
        XCTAssertEqual(links.sessions[3].badge, BotSessionBadge(label: "待你决定", tone: .attention))
        XCTAssertEqual(links.sessions[3].needsUserQuestion, "要不要删旧表？")
        XCTAssertEqual(links.sessions[4].badge, BotSessionBadge(label: "等你处理", tone: .attention))
        XCTAssertEqual(links.sessions[5].badge, BotSessionBadge(label: "电脑离线", tone: .muted))
        XCTAssertEqual(links.sessions[5].engineLabel, "Antigravity")
        XCTAssertEqual(links.sessions[6].badge, BotSessionBadge(label: "已失效", tone: .muted))
        XCTAssertEqual(links.sessions[6].displayTitle, "Codex")
        XCTAssertNil(links.sessions[6].needsUserQuestion)
        XCTAssertTrue(links.sessions[6].gone)
        XCTAssertEqual(links.sessions[6].dispatch?.status.isOpen, true, "gone sessions with open dispatches still require unlink confirmation")
        XCTAssertEqual(links.candidates[0].displayTitle, "other")
        XCTAssertEqual(links.candidates[1].displayTitle, "d2:zcode:c2")

        // Falls back to devices discovered in sessions/candidates when `devices` is empty.
        let noDevices = BotLinks(projects: [], sessions: [links.sessions[0]], candidates: links.candidates, devices: [])
        XCTAssertEqual(noDevices.availableDevices.map(\.id), ["d1", "d2"])
    }

    @MainActor
    func testWorkspaceStoreMainBotActionsAnd403Handling() async throws {
        let core = StubCore()
        core.handle { request in
            switch request.path {
            case "/api/state":
                return .json(["sync": syncJSON(), "bots": [["id": "b1", "name": "总管", "is_main": 1]]])
            case "/api/bots", "/api/bots/projects/add":
                return .json(["id": "b1"])
            case "/api/bots/links":
                return .json(["error": "此账号没有管理 Agent 关联的权限"], status: 403)
            default:
                return .json(["ok": true])
            }
        }
        let store = WorkspaceStore(client: core.client())
        let createdID = try await store.createMainAgent(name: "总管", instructions: "默认入口")
        XCTAssertEqual(createdID, "b1")
        XCTAssertEqual(core.recorded("/api/bots").first?.json["main"] as? Bool, true)
        XCTAssertEqual(store.bots.first?.isMain, true)

        try await store.setMainBot(botID: "b1")
        XCTAssertEqual(core.recorded("/api/bots/main").first?.json["botId"] as? String, "b1")

        let projectID = try await store.addBotProject(botID: "b1", deviceId: "d1", cwd: "/srv/app", label: "主站")
        XCTAssertEqual(projectID, "b1")
        try await store.removeBotProject(id: "p1")
        try await store.linkBotSession(botID: "b1", key: "d1:claude:s1")
        try await store.unlinkBotSession(key: "d1:claude:s1")
        XCTAssertEqual(core.recorded("/api/state").count, 6)

        do {
            _ = try await store.botLinks(botID: "b1")
            XCTFail("expected 403 error")
        } catch let error as CoreError {
            XCTAssertEqual(error.status, 403)
            XCTAssertEqual(error.message, "此账号没有管理 Agent 关联的权限")
            XCTAssertFalse(store.ended, "403 on bot links must not end the user's session")
        }
    }

    func testGoneLinkedSessionPreservesOpenDispatchStatusForUnlinkConfirmation() throws {
        func makeGoneSession(status: String?) throws -> BotLinkedSession {
            var row: [String: Any] = [
                "key": "d1:codex:lost", "deviceId": "d1", "engine": "codex", "title": "", "cwd": "",
                "state": "stopped", "online": false, "origin": "linked", "gone": true,
            ]
            row["dispatch"] = status.map { ["id": "disp-\($0)", "title": "任务", "status": $0, "reworkCount": 0] } ?? NSNull()
            let links = try decode(BotLinks.self, ["sessions": [row]])
            return try XCTUnwrap(links.sessions.first)
        }

        XCTAssertEqual(try makeGoneSession(status: "running").dispatch?.status.isOpen, true)
        XCTAssertEqual(try makeGoneSession(status: "reviewing").dispatch?.status.isOpen, true)
        XCTAssertEqual(try makeGoneSession(status: "needs_user").dispatch?.status.isOpen, true)
        XCTAssertEqual(try makeGoneSession(status: "accepted").dispatch?.status.isOpen, false)
        XCTAssertEqual(try makeGoneSession(status: "cancelled").dispatch?.status.isOpen, false)
        XCTAssertNil(try makeGoneSession(status: nil).dispatch)
    }

    @MainActor
    func testCancelDispatchByCapturedIdKeepsOldIdAfterNewDispatchStartsOnSameSession() async throws {
        let core = StubCore()
        core.handle { _ in .json(["ok": true]) }
        let suite = "BotLinksTests-\(UUID().uuidString)"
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
