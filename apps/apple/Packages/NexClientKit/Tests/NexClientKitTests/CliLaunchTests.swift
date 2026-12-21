import XCTest
@testable import NexClientKit

final class CliLaunchLogicTests: XCTestCase {
    func testBranchNames() {
        let name = CliLaunches.randomBranch()
        XCTAssertTrue(name.hasPrefix("nexagent/"))
        XCTAssertEqual(name.count, "nexagent/".count + 6)
        XCTAssertNil(CliLaunches.branchProblem(name))
        XCTAssertNil(CliLaunches.branchProblem("feature/chat-1.2"))
        XCTAssertEqual(CliLaunches.branchProblem("  "), "需要分支名称")
        for bad in ["login fix", "-x", "a..b", "a//b", "a/", "a.lock", "分支", "a."] { XCTAssertEqual(CliLaunches.branchProblem(bad), "分支名称不合法", bad) }
    }

    func testPlaceholderRowAndKeys() {
        let launch = CliLaunches.make(CliLaunchRequest(deviceId: "d1", engine: .codex, cwd: "/work/app", branch: "nexagent/abc123", message: "修一下登录页\n细节"), now: 5)
        XCTAssertTrue(CliLaunches.isLaunchKey(launch.key))
        XCTAssertFalse(CliLaunches.isLaunchKey("d1:claude:s1"))
        XCTAssertFalse(CliLaunches.isLaunchKey(nil))
        let row = CliLaunches.row(launch)
        XCTAssertEqual(row.title, "修一下登录页")
        XCTAssertEqual(row.state, .running)
        XCTAssertEqual(row.engine, .codex)
        XCTAssertEqual(row.gitBranch, "nexagent/abc123")
        var failed = launch; failed.phase = .failed("x")
        XCTAssertEqual(CliLaunches.row(failed).state, .stopped)
        XCTAssertEqual(CliLaunches.row(CliLaunches.make(CliLaunchRequest(deviceId: "d1", engine: .claude, cwd: "/w"), now: 1)).title, "新会话")
        let switched = CliLaunches.make(CliLaunchRequest(deviceId: "d1", engine: .claude, cwd: "/w", switchBranch: "dev"), now: 2)
        XCTAssertEqual(CliLaunches.row(switched).gitBranch, "dev")
    }

    func testWorktreePlaceholderUsesMainProjectWithoutChangingLaunchDirectory() {
        let request = CliLaunchRequest(deviceId: "d1", engine: .claude, cwd: "/checkouts/topic", repoRoot: "/work/app")
        let row = CliLaunches.row(CliLaunches.make(request, now: 1))
        XCTAssertEqual(row.cwd, "/checkouts/topic")
        XCTAssertEqual(CliSessions.projectRoot(row), "/work/app")

        let legacy = CliLaunchRequest(deviceId: "d1", engine: .codex, cwd: "/work/.nexbot-worktrees/app/topic")
        XCTAssertEqual(CliSessions.projectRoot(CliLaunches.row(CliLaunches.make(legacy, now: 2))), "/work/app")
    }

    func testWorkerEffortIsNotTheCatalogDefaultOrAnOldAppliedChoice() throws {
        let json = #"{"key":"d:claude:s","deviceId":"d","hidden":false,"online":true,"engine":"claude","nativeId":"s","cwd":"/w","title":"worker","state":"running","lastActivityAt":1,"effort":"xhigh"}"#
        let session = try JSONDecoder().decode(CliSession.self, from: Data(json.utf8))
        XCTAssertEqual(session.effort, "xhigh")
        XCTAssertEqual(CliLaunches.sessionEffort(reported: session.effort, chosen: nil, applied: nil), "xhigh")
        XCTAssertEqual(CliLaunches.sessionEffort(reported: session.effort, chosen: "high", applied: "high"), "xhigh")
        XCTAssertEqual(CliLaunches.sessionEffort(reported: session.effort, chosen: "medium", applied: "high"), "medium")
        XCTAssertEqual(CliLaunches.sessionEffort(reported: nil, chosen: nil, applied: nil), "")
        let levels = ["low", "medium", "high", "xhigh"]
        XCTAssertEqual(CliLaunches.dynamicSessionEffort(engine: .agy, offered: levels, reported: "xhigh", chosen: nil, applied: nil, catalogDefault: nil), "xhigh")
        XCTAssertEqual(CliLaunches.dynamicSessionEffort(engine: .agy, offered: levels, reported: "xhigh", chosen: "high", applied: "high", catalogDefault: nil), "xhigh")
        XCTAssertEqual(CliLaunches.dynamicSessionEffort(engine: .agy, offered: levels, reported: "xhigh", chosen: "medium", applied: "xhigh", catalogDefault: nil), "medium")
        XCTAssertEqual(CliLaunches.dynamicSessionEffort(engine: .agy, offered: levels, reported: nil, chosen: nil, applied: nil, catalogDefault: "xhigh"), "xhigh")
        XCTAssertEqual(CliLaunches.dynamicSessionEffort(engine: .agy, offered: levels, reported: nil, chosen: nil, applied: nil, catalogDefault: nil), "")
    }

    func testCatalogAndCapabilityDecode() throws {
        let json = #"{"models":[{"id":"auto/claude-opus-5-5[1m]","label":"Opus 5.5","efforts":["low","high"]},{"label":"no id"},{"id":"opus","label":"Opus"}],"current":"opus","currentEffort":"high"}"#
        let catalog = try JSONDecoder().decode(CliModelCatalog.self, from: Data(json.utf8))
        XCTAssertEqual(catalog.models.map(\.id), ["auto/claude-opus-5-5[1m]", "opus"])
        XCTAssertEqual(catalog.current, "opus")
        XCTAssertEqual(CliLaunches.efforts(engine: .claude, models: catalog.models, model: "auto/claude-opus-5-5[1m]"), ["low", "high"])
        XCTAssertEqual(CliLaunches.efforts(engine: .claude, models: catalog.models, model: "opus"), ["low", "medium", "high", "xhigh", "max"])
        let cap = try JSONDecoder().decode(CliCapability.self, from: Data(#"{"version":1,"engines":["claude"],"terminal":{"name":"herdr-core","version":"1","ready":true},"features":["models",3]}"#.utf8))
        XCTAssertEqual(cap.features, ["models"])
        let old = try JSONDecoder().decode(CliCapability.self, from: Data(#"{"version":1,"engines":["claude"],"terminal":{"name":"herdr-core","version":"1","ready":true}}"#.utf8))
        XCTAssertEqual(old.features, [])
    }

    func testProviderGroupsAndDisplayLabels() throws {
        let json = """
        {
          "current": "account:bigmodel-start-plan/GLM-5.3-Flash",
          "currentEffort": "max",
          "models": [
            {"id":"p-zhipu/glm-5.3","label":"GLM-5.3","description":"智谱","provider":"p-zhipu","providerLabel":"智谱","providerBadge":"API","providerKind":"api","efforts":["high"]},
            {"id":"account:bigmodel-individual-coding-plan/GLM-5.3","label":"GLM-5.3","description":"BigModel","provider":"account:bigmodel-individual-coding-plan","providerLabel":"BigModel","providerBadge":"个人","providerKind":"plan","efforts":["high","max"]},
            {"id":"account:bigmodel-start-plan/GLM-5.3-Flash","label":"GLM-5.3-Flash","description":"Start Plan","provider":"account:bigmodel-start-plan","providerLabel":"Start Plan","providerBadge":"免费","providerKind":"plan","efforts":["low","max"]}
          ]
        }
        """
        let catalog = try JSONDecoder().decode(CliModelCatalog.self, from: Data(json.utf8))
        let groups = CliLaunches.providerGroups(catalog.models)
        XCTAssertEqual(groups.map(\.id), ["account:bigmodel-individual-coding-plan", "account:bigmodel-start-plan", "p-zhipu"])
        XCTAssertEqual(groups.map(\.displayTitle), ["BigModel · 个人", "Start Plan · 免费", "智谱 · API"])
        XCTAssertEqual(groups.map(\.isPlan), [true, true, false])
        XCTAssertEqual(CliLaunches.modelDisplayLabel(catalog.models, id: "account:bigmodel-start-plan/GLM-5.3-Flash"), "GLM-5.3-Flash")
        XCTAssertEqual(CliLaunches.modelDisplayLabel(catalog.models, id: "p-zhipu/glm-5.3"), "智谱 · GLM-5.3")
        XCTAssertEqual(CliLaunches.modelDisplayLabel(catalog.models, id: "account:bigmodel-individual-coding-plan/GLM-5.3"), "BigModel · GLM-5.3")
        XCTAssertEqual(CliLaunches.modelDisplayLabel([], id: "account:bigmodel-start-plan/GLM-5.3-Flash"), "Start Plan · GLM-5.3-Flash")
    }
}

/// Answers the requests of one launch test; counts what it saw.
private final class LaunchCore: @unchecked Sendable {
    let lock = NSLock()
    var started = false
    var startFailures = 0
    var sendNotFound = 0
    var sends = 0

    func respond(_ r: RecordedRequest) -> StubResponse {
        lock.withLock {
            switch (r.method, r.path) {
            case ("GET", "/api/cli-agents"):
                let device: [String: Any] = ["id": "d1", "name": "办公室", "online": true,
                                             "cliAgents": ["version": 1, "engines": ["claude"], "terminal": ["name": "herdr-core", "version": "1", "ready": true], "features": ["launchOptions", "models"]]]
                return .json(["devices": [device], "sessions": started ? [cliSessionJSON("d1:claude:new1", state: "running")] : [], "requests": []])
            case ("POST", "/api/cli-agents/start"):
                if startFailures > 0 { startFailures -= 1; return .json(["error": "工作树已存在", "code": "invalid"], status: 400) }
                started = true
                return .json(["key": "d1:claude:new1"])
            case ("POST", "/api/cli-agents/send"):
                sends += 1
                if sendNotFound > 0 { sendNotFound -= 1; return .json(["error": "会话不存在", "code": "not_found"], status: 404) }
                return .json(["turn": 1, "started": true])
            case ("GET", "/api/cli-agents/models"):
                return .json(["current": "opus", "models": [["id": "auto/claude-opus-5-5[1m]", "label": "Opus 5.5 · 网关"]]])
            default:
                return .json(["items": [], "more": false, "requests": []])
            }
        }
    }
}

@MainActor
final class CliLaunchModelTests: XCTestCase {
    private func model(_ core: LaunchCore) async -> (CliAgentsModel, StubCore) {
        let stub = StubCore()
        stub.handle { core.respond($0) }
        let client = stub.client()
        let model = CliAgentsModel(client: { client }, defaults: UserDefaults(suiteName: "cli-launch-\(UUID().uuidString)")!)
        model.launchRetryNanos = 10_000_000
        await model.refresh()
        return (model, stub)
    }

    func testAttachmentThresholdAndInlineFallback() async throws {
        let stub = StubCore()
        stub.handle { request in
            if request.path == "/api/cli-agents/uploads/prepare" { return .json(["mode": "core"]) }
            if request.path == "/api/cli-agents/attach" { return .json(["path": "/tmp/sample.bin"]) }
            return .json(["error": "unexpected request"], status: 400)
        }
        let client = stub.client()
        let limit = 1024 * 1024
        for size in [limit, limit + 1] {
            let path = try await client.cliAttachFile(key: "d:agy:test", name: "sample.bin", data: Data(repeating: 8, count: size))
            XCTAssertEqual(path, "/tmp/sample.bin")
        }
        let plans = stub.recorded("/api/cli-agents/uploads/prepare")
        XCTAssertEqual(plans.count, 1)
        XCTAssertEqual(plans.first?.json["size"] as? Int, limit + 1)
        XCTAssertEqual(stub.recorded("/api/cli-agents/attach").map(\.body.count), [limit, limit + 1])
    }

    func testRefusesUnknownUploadTargetWithoutResendingTheBodyToCore() async throws {
        let stub = StubCore()
        stub.handle { _ in .json(["mode": "oss", "objectUrl": "https://other.invalid/file"]) }
        do {
            _ = try await stub.client().cliAttachFile(key: "d:agy:test", name: "sample.bin", data: Data(repeating: 0, count: 1024 * 1024 + 1))
            XCTFail("unexpected upload")
        } catch {
            XCTAssertEqual(CoreError.wrap(error).message, "附件上传凭证无效")
        }
        XCTAssertEqual(stub.recorded().map(\.path), ["/api/cli-agents/uploads/prepare"])
    }

    func testLocalImageEchoAndUploadedPathUseTheSameBytes() async throws {
        let stub = StubCore()
        let path = "/api/cli-agents/images/12345678-0000-4000-8000-000000000000"
        stub.handle { request in
            if request.method == "POST", request.path == "/api/cli-agents/images" { return .json(["path": path]) }
            return .json(["error": "unexpected image download"], status: 404)
        }
        let client = stub.client()
        let model = CliAgentsModel(client: { client }, defaults: UserDefaults(suiteName: "cli-preview-\(UUID().uuidString)")!)
        let image = CliImageUpload(name: "local.png", data: Data([137, 80, 78, 71]))
        let message = try await model.imageMessage("d1:claude:s1", text: "检查", images: [image])
        XCTAssertEqual(message, "检查\n\n![local.png](\(path))")
        let preview = try await model.downloadImage(path)
        XCTAssertEqual(preview, image.data)
        XCTAssertEqual(stub.recorded().count, 1)
        let launch = model.launch(CliLaunchRequest(deviceId: "d1", engine: .claude, cwd: "/work/app", images: [image]))
        XCTAssertEqual(model.echoes[launch]?.localImages, [image])
        model.stop()
    }

    func testLaunchKeepsPastedWhitespaceWithoutChangingOrdinaryInput() async {
        let singleLine = "  " + String(repeating: "文", count: 201) + "\t "
        let spaces = String(repeating: " ", count: 201)
        for (input, preserve, expected) in [(singleLine, true, singleLine), (spaces, true, spaces),
                                            ("  正文  ", false, "正文")] {
            let (workspace, stub) = await model(LaunchCore())
            defer { workspace.stop() }
            _ = workspace.launch(CliLaunchRequest(deviceId: "d1", engine: .claude, cwd: "/work/app",
                                                   message: input, preserveWhitespace: preserve))
            await eventually { workspace.launches.isEmpty }
            let sends = stub.recorded("/api/cli-agents/send")
            XCTAssertEqual(sends.count, 1)
            XCTAssertEqual(sends.first?.json["text"] as? String, expected)
        }
    }

    func testLaunchShowsAtOnceThenHandsOverToTheSession() async {
        let core = LaunchCore()
        core.sendNotFound = 2
        let (model, stub) = await model(core)
        let key = model.launch(CliLaunchRequest(deviceId: "d1", engine: .claude, cwd: "/work/app", branch: "nexagent/abc123", message: "修一下登录页", model: "auto/claude-opus-5-5[1m]", effort: "high", baseBranch: "release"))
        // no waiting: the placeholder is listed and selected right away
        XCTAssertEqual(model.selectedKey, key)
        XCTAssertEqual(model.selectedLaunch?.request.message, "修一下登录页")
        XCTAssertEqual(model.displaySessions.first?.key, key)
        await eventually { model.launches.isEmpty }
        XCTAssertEqual(model.selectedKey, "d1:claude:new1")
        XCTAssertEqual(model.echoes["d1:claude:new1"]?.text, "修一下登录页")
        XCTAssertEqual(model.echoes["d1:claude:new1"]?.nativeQueued, false)
        XCTAssertEqual(core.lock.withLock { core.sends }, 3, "a not-yet-listed session is tried again")
        let body = stub.recorded("/api/cli-agents/start").first?.json
        XCTAssertEqual(body?["worktreeBranch"] as? String, "nexagent/abc123")
        XCTAssertEqual(body?["worktreeBaseBranch"] as? String, "release")
        XCTAssertNil(body?["branch"])
        XCTAssertEqual(body?["model"] as? String, "auto/claude-opus-5-5[1m]")
        XCTAssertEqual(body?["effort"] as? String, "high")
        XCTAssertNotNil(body?["requestId"] as? String)
        let sends = stub.recorded("/api/cli-agents/send")
        XCTAssertEqual(sends.last?.json["text"] as? String, "修一下登录页")
        XCTAssertEqual(Set(sends.compactMap { $0.json["requestId"] as? String }).count, 1)
        XCTAssertEqual(Set(sends.compactMap { $0.json["clientMessageId"] as? String }).count, 1)
    }

    func testFailedStartStaysWithARetryOfTheSameRequest() async {
        let core = LaunchCore()
        core.startFailures = 1
        let (model, stub) = await model(core)
        _ = model.launch(CliLaunchRequest(deviceId: "d1", engine: .claude, cwd: "/work/app", branch: "nexagent/abc123"))
        await eventually { if case .failed = model.launches.first?.phase { return true }; return false }
        XCTAssertEqual(model.launches.first?.phase, .failed("工作树已存在"))
        model.retryLaunch(model.launches[0].id)
        await eventually { model.launches.isEmpty }
        let ids = stub.recorded("/api/cli-agents/start").map { $0.json["requestId"] as? String }
        XCTAssertEqual(ids.count, 2)
        XCTAssertEqual(ids[0], ids[1])
        XCTAssertTrue(stub.recorded("/api/cli-agents/send").isEmpty, "no first message, nothing sent")
        XCTAssertEqual(model.selectedKey, "d1:claude:new1")
    }

    func testModelsComeFromTheComputer() async {
        let (model, stub) = await model(LaunchCore())
        let catalog = await model.models(deviceId: "d1", engine: .claude)
        XCTAssertEqual(catalog.models.map(\.label), ["Opus 5.5 · 网关"])
        XCTAssertEqual(stub.recorded("/api/cli-agents/models").first?.query, "deviceId=d1&engine=claude")
        _ = await model.models(deviceId: "d1", engine: .claude)
        XCTAssertEqual(stub.recorded("/api/cli-agents/models").count, 1, "a minute's cache")
        // a computer that cannot list them gets the built-in suggestions
        let unknown = await model.models(deviceId: "d9", engine: .claude)
        XCTAssertEqual(unknown.models.map(\.id), ["fable", "opus", "sonnet", "haiku"])
    }
}
