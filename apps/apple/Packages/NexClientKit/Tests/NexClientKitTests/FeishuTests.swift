import XCTest
@testable import NexClientKit

nonisolated(unsafe) private let feishuState: [String: Any] = [
    "sync": syncJSON(),
    "bots": [["id": "b1", "name": "秘书", "version": 1, "policy_version": 1, "policy_json": "{\"tools\":[]}", "expertise_json": "[]"]],
    "connectors": [
        ["id": "c1", "kind": "mcp", "name": "团队库", "url": "http://127.0.0.1:9/mcp", "transport": "http", "enabled": true, "version": 2, "hasToken": false, "tools": [], "error": NSNull(), "grants": []],
        ["id": "c2", "kind": "feishu", "name": "飞书", "url": "https://open.feishu.cn", "transport": "http", "enabled": true, "version": 2, "hasToken": false, "tools": [], "error": NSNull(), "grants": []],
    ],
    "feishu": [
        "job": ["stage": "qr", "url": "https://open.feishu.cn/page/cli?x=1", "expiresAt": 1_760_000_000_000],
        "userAuth": ["stage": "error", "error": "授权账号与应用主人不一致"],
        "apps": [["id": "f1", "appId": "cli_a", "brand": "feishu", "status": "connected", "error": NSNull(), "ownerBound": true, "botId": "b1", "botName": "秘书",
                  "enabled": true, "version": 2, "userAuthorized": true, "userScopes": ["docx:document", "offline_access"], "userExpiresAt": 1_760_000_000_000,
                  "name": "Nex 金融", "avatarUrl": "https://example.invalid/a.png", "groupCount": 3],
                 ["id": "f2", "appId": "cli_b", "brand": "lark", "status": "error", "error": "App Secret 已失效", "ownerBound": false, "botId": "b1", "botName": "秘书",
                  "enabled": true, "version": 5, "userAuthorized": false, "userScopes": [], "userExpiresAt": NSNull()]],
    ],
]

nonisolated(unsafe) private let feishuGroup: [String: Any] = ["chatId": "oc_1", "name": "投研群", "kind": "group", "members": 5, "claimed": false, "trigger": "topic", "replyInThread": false, "context": "", "version": 1]

@MainActor
final class FeishuTests: XCTestCase {
    private func makeStore(_ core: StubCore) -> WorkspaceStore {
        WorkspaceStore(client: core.client(), timing: SyncTiming(debounce: 0.01, fallbackInterval: 100, backoff: Backoff(initial: 0.01, maximum: 0.01)))
    }
    private func loaded(_ response: @escaping @Sendable (RecordedRequest) -> StubResponse = { _ in .json(["ok": true]) }) async -> (StubCore, WorkspaceStore) {
        let core = StubCore()
        core.handle { r in r.path == "/api/state" ? .json(feishuState) : response(r) }
        let store = makeStore(core); await store.refresh()
        return (core, store)
    }

    func testDecodesFeishuState() async throws {
        let (_, store) = await loaded()
        let s = try XCTUnwrap(store.state)
        XCTAssertEqual(s.connectors.first { $0.kind == "feishu" }?.id, "c2")
        XCTAssertEqual(s.connectors.first { $0.kind == "mcp" }?.id, "c1")
        let feishu = try XCTUnwrap(s.feishu)
        XCTAssertEqual(feishu.job?.stage, "qr")
        XCTAssertEqual(feishu.job?.url, "https://open.feishu.cn/page/cli?x=1")
        XCTAssertEqual(feishu.userAuth?.error, "授权账号与应用主人不一致")
        XCTAssertTrue(feishu.job?.isRunning == true)
        XCTAssertTrue(feishu.needsPolling)
        let app = try XCTUnwrap(feishu.app)
        XCTAssertEqual(app.id, "f1"); XCTAssertEqual(app.appID, "cli_a"); XCTAssertEqual(app.brand, "feishu")
        XCTAssertEqual(app.statusLabel, "已连接"); XCTAssertTrue(app.ownerBound); XCTAssertTrue(app.enabled); XCTAssertEqual(app.version, 2)
        XCTAssertEqual(app.botID, "b1"); XCTAssertEqual(app.botName, "秘书")
        XCTAssertTrue(app.userAuthorized); XCTAssertEqual(app.userScopes, ["docx:document", "offline_access"])
        XCTAssertEqual(app.userAuthLabel, "已授权 · 2 项权限")
        XCTAssertNotNil(app.userExpiresAt)
        XCTAssertEqual(app.displayName, "Nex 金融"); XCTAssertEqual(app.groupCount, 3)
        XCTAssertEqual(feishu.apps.count, 2)
        XCTAssertEqual(feishu.app("f2")?.displayName, "秘书"); XCTAssertEqual(feishu.app("f2")?.groupCount, 0)
    }

    func testFeishuCalls() async throws {
        let (core, store) = await loaded { r in
            switch r.path {
            case "/api/feishu/save": .json(["id": "f9"])
            case "/api/feishu/bind/start": .json(["code": "123456"])
            default: .json(["ok": true])
            }
        }
        try await store.startFeishuRegister(botID: "b1") // several apps are allowed
        XCTAssertEqual(core.recorded("/api/feishu/register/start").count, 1)
        try await store.cancelFeishuRegister()
        XCTAssertEqual(core.recorded("/api/feishu/register/cancel").count, 1)
        let newID = try await store.saveFeishuApp(appID: "cli_x", secret: "s", brand: "lark", botID: "b1")
        XCTAssertEqual(newID, "f9")
        var j = core.recorded("/api/feishu/save")[0].json
        XCTAssertEqual(j["appId"] as? String, "cli_x"); XCTAssertEqual(j["appSecret"] as? String, "s"); XCTAssertEqual(j["brand"] as? String, "lark"); XCTAssertEqual(j["botId"] as? String, "b1")
        let code = try await store.startFeishuBind(appID: "f2")
        XCTAssertEqual(code, "123456")
        XCTAssertEqual(core.recorded("/api/feishu/bind/start")[0].json["id"] as? String, "f2")
        try await store.startFeishuUserAuth(appID: "f1")
        XCTAssertEqual(core.recorded("/api/feishu/user-auth/start")[0].json["id"] as? String, "f1")
        try await store.cancelFeishuUserAuth()
        XCTAssertEqual(core.recorded("/api/feishu/user-auth/cancel").count, 1)
        try await store.setFeishuEnabled(appID: "f2", false)
        j = core.recorded("/api/feishu/toggle")[0].json
        XCTAssertEqual(j["id"] as? String, "f2"); XCTAssertEqual(j["version"] as? Int, 5); XCTAssertEqual(j["enabled"] as? Bool, false)
        try await store.removeFeishu(appID: "f1")
        j = core.recorded("/api/feishu/delete")[0].json
        XCTAssertEqual(j["id"] as? String, "f1"); XCTAssertEqual(j["version"] as? Int, 2)
    }

    func testFeishuGroups() async throws {
        let (core, store) = await loaded { r in
            switch r.path {
            case "/api/feishu/groups": .json(["groups": [feishuGroup, ["chatId": "oc_2", "name": "盯盘", "kind": "topic", "members": NSNull(), "claimed": true, "trigger": "always", "replyInThread": false, "context": "只谈港股", "version": 3]], "error": NSNull()])
            case "/api/feishu/groups/save": .json(feishuGroup.merging(["claimed": true, "trigger": "ambient", "replyInThread": true, "context": "先给结论", "version": 2]) { $1 })
            default: .json(["ok": true])
            }
        }
        let list = try await store.feishuGroups(appID: "f1")
        XCTAssertNil(list.error)
        XCTAssertEqual(list.groups.map(\.chatID), ["oc_1", "oc_2"])
        XCTAssertEqual(list.groups[0].summary, "普通群 · 5 人 · 未开放")
        XCTAssertEqual(list.groups[1].summary, "话题群 · 必须 @ · 已设上下文")
        XCTAssertTrue(list.groups[1].isTopicGroup)
        let saved = try await store.saveFeishuGroup(appID: "f1", group: list.groups[0], trigger: "ambient", replyInThread: true, context: "先给结论")
        let j = core.recorded("/api/feishu/groups/save")[0].json
        XCTAssertEqual(j["id"] as? String, "f1"); XCTAssertEqual(j["chatId"] as? String, "oc_1"); XCTAssertEqual(j["trigger"] as? String, "ambient")
        XCTAssertEqual(j["replyInThread"] as? Bool, true); XCTAssertEqual(j["context"] as? String, "先给结论"); XCTAssertEqual(j["version"] as? Int, 1)
        XCTAssertEqual(saved.summary, "普通群 · 5 人 · 默认应答 · 开话题回复 · 已设上下文")
        let jevGroup = FeishuGroup(row: [
            "chatId": "oc_jev", "name": "吹水群", "kind": "group", "members": 6, "claimed": true,
            "trigger": "jev", "replyInThread": false, "context": "", "version": 1,
            "jevConfig": .object(["aliases": .array([.string("Man")]), "directThreshold": .number(0.35), "banterThreshold": .number(0.81), "jevContextCount": .number(5), "botContextCount": .number(8)]),
        ])
        XCTAssertEqual(jevGroup.summary, "普通群 · 6 人 · 智能插话（Jev） · 直接回复")
        XCTAssertEqual(jevGroup.jevConfig.aliases, ["Man"])
        XCTAssertEqual(jevGroup.jevConfig.botContextCount, 8)
        let legacyGroup = FeishuGroup(row: [
            "chatId": "oc_jev_legacy", "name": "测试群", "kind": "group", "members": 6, "claimed": true,
            "trigger": "jev", "replyInThread": false, "context": "", "version": 1,
            "jevConfig": .object([
                "aliases": .array([.string("测试别名")]), "directThreshold": .number(0.4), "banterThreshold": .number(0.85),
                "banterEnabled": .bool(false), "interactionStyle": .string("quiet"), "observeSocial": .bool(true),
            ]),
        ])
        let custom = FeishuJevConfig(aliases: ["测试别名"], directThreshold: 0.4, banterThreshold: 0.85, banterEnabled: false)
        XCTAssertEqual(legacyGroup.jevConfig, custom)
        XCTAssertEqual(try JSONDecoder().decode(FeishuJevConfig.self, from: JSONEncoder().encode(custom)), custom)
    }

    func testFeishuGuardsWithoutApp() async throws {
        var bare = feishuState; bare["feishu"] = ["job": NSNull(), "userAuth": NSNull(), "apps": []]
        let core = StubCore()
        core.handle { r in r.path == "/api/state" ? .json(bare) : .json(["ok": true]) }
        let store = makeStore(core); await store.refresh()
        await XCTAssertThrowsErrorAsync(try await store.startFeishuBind(appID: "f1"))
        await XCTAssertThrowsErrorAsync(try await store.setFeishuEnabled(appID: "f1", false))
        try await store.startFeishuRegister(botID: "b1") // no app → allowed
        XCTAssertEqual(core.recorded("/api/feishu/register/start").count, 1)
    }
}

@MainActor @discardableResult
private func XCTAssertThrowsErrorAsync<T: Sendable>(_ expression: @autoclosure () async throws -> T, file: StaticString = #filePath, line: UInt = #line) async -> Error? {
    do { _ = try await expression(); XCTFail("Expected error", file: file, line: line); return nil }
    catch { return error }
}
