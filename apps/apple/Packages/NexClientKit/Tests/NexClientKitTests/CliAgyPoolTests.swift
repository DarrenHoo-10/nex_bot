import XCTest
@testable import NexClientKit

final class CliAgyPoolTests: XCTestCase {
    // MARK: - URL Validation, Normalization, Default Name, Display Host
    // Expected outputs verified against Node `shared/cli-accounts.ts` (`cliAgyPoolGatewayUrl`)
    // and `AccountManagerDialog.tsx` / `AccountWeeklyQuota.tsx` (`poolDefaultName` / `accountHost`).

    func testGatewayUrlNormalizationMatchesWeb() {
        let cases: [(input: String, gateway: String, defaultName: String, host: String)] = [
            ("https://pool.example.test", "https://pool.example.test", "pool.example.test", "pool.example.test"),
            ("https://pool.example.test/", "https://pool.example.test", "pool.example.test", "pool.example.test"),
            ("https://pool.example.test///", "https://pool.example.test", "pool.example.test", "pool.example.test"),
            ("  https://pool.example.test/  ", "https://pool.example.test", "pool.example.test", "pool.example.test"),
            ("HTTPS://POOL.EXAMPLE.TEST/path/", "https://pool.example.test/path", "pool.example.test", "pool.example.test"),
            ("https://pool.example.test:443/v1/", "https://pool.example.test/v1", "pool.example.test", "pool.example.test"),
            ("https://pool.example.test:443", "https://pool.example.test", "pool.example.test", "pool.example.test"),
            ("https://pool.example.test:8443/v1/", "https://pool.example.test:8443/v1", "pool.example.test", "pool.example.test:8443"),
            ("https://pool.example.test:8443", "https://pool.example.test:8443", "pool.example.test", "pool.example.test:8443"),
            ("https://pool_1.example.test/v1/api", "https://pool_1.example.test/v1/api", "pool_1.example.test", "pool_1.example.test"),
            ("http://localhost:8080/", "http://localhost:8080", "localhost", "localhost:8080"),
            ("http://localhost:80/", "http://localhost", "localhost", "localhost"),
            ("http://localhost", "http://localhost", "localhost", "localhost"),
            ("http://LOCALHOST:3000/api/", "http://localhost:3000/api", "localhost", "localhost:3000"),
            ("http://127.0.0.1:9000/", "http://127.0.0.1:9000", "127.0.0.1", "127.0.0.1:9000"),
            ("http://127.0.0.1:80", "http://127.0.0.1", "127.0.0.1", "127.0.0.1"),
            ("http://[::1]:8080/v1/", "http://[::1]:8080/v1", "::1", "[::1]:8080"),
            ("http://[::1]:80/", "http://[::1]", "::1", "[::1]"),
            ("http://[::1]", "http://[::1]", "::1", "[::1]"),
            ("https://[::1]:443/", "https://[::1]", "::1", "[::1]"),
            ("https://[2001:db8::1]:8443/", "https://[2001:db8::1]:8443", "2001:db8::1", "[2001:db8::1]:8443"),
            ("https://[2001:db8:0:0::1]:443/", "https://[2001:db8::1]", "2001:db8::1", "[2001:db8::1]"),
        ]

        for entry in cases {
            XCTAssertEqual(CliAgyPool.normalizedGatewayUrl(entry.input), entry.gateway, "gateway for \(entry.input)")
            XCTAssertEqual(CliAgyPool.defaultName(for: entry.input), entry.defaultName, "defaultName for \(entry.input)")
            XCTAssertEqual(CliAgyPool.displayHost(for: entry.input), entry.host, "host for \(entry.input)")
        }
    }

    func testGatewayUrlRejectsUnsafeAndDivergentInputs() {
        let rejected = [
            "",
            "   ",
            "pool.example.test",
            "http://pool.example.test",
            "http://0.0.0.0:8080",
            "http://127.0.0.2:8080",
            "http://[::ffff:127.0.0.1]",
            "ftp://pool.example.test",
            "https://user:pass@pool.example.test",
            "https://user@pool.example.test",
            "https://:pass@pool.example.test",
            "https://@pool.example.test",
            "https://pool.example.test?a=1",
            "https://pool.example.test?",
            "https://pool.example.test#frag",
            "https://pool.example.test#",
            "https://pool.example.test/a b",
            "https://pool.example.test/a\tb",
            "https://pool.example.test/a\nb",
            "https://pool.example.test/a&b",
            "https://pool.example.test/a|b",
            "https://pool.example.test/a<b",
            "https://pool.example.test/a>b",
            "https://pool.example.test/a^b",
            "https://pool.example.test/a%20b",
            "https://pool.example.test/a!b",
            "https://pool.example.test/a\"b",
            "https://pool.example.test\\path",
            "https:pool.example.test",
            "https:/pool.example.test",
            "https://",
            "https:///path",
            "https://例.example.test/v1/",
            "https://pool.example.test/中文",
            "https://pool.example.test:0/",
            "https://pool.example.test:65536/",
            "https://pool.example.test:/",
            "https://pool.example.test:abc/",
            "https://[not-ipv6]",
            "https://256.256.256.256",
            "https://example.123",
            "https://127.1",
            "http://127.1",
            "http://2130706433",
            "http://0x7f000001",
            "https://pool.example.test/a/../b/",
            "https://pool.example.test/./a",
            "https://pool.example.test/a\0b",
            "https://a..b",
            "https://.example.test",
        ]

        for input in rejected {
            XCTAssertNil(CliAgyPool.normalizedGatewayUrl(input), "expected nil for \(input)")
        }
        // Fallback displayHost returns raw string when unparseable (matching web `accountHost` catch branch).
        XCTAssertEqual(CliAgyPool.displayHost(for: "not-a-url"), "not-a-url")
        XCTAssertEqual(CliAgyPool.defaultName(for: "not-a-url"), "")
        // Default name still extracts host for non-loopback http while user is typing (matching web `poolDefaultName`).
        XCTAssertEqual(CliAgyPool.defaultName(for: "http://pool.example.test"), "pool.example.test")
    }

    // MARK: - Models, Encoding & Redaction

    func testUpsertEncodingOmitsNilAgyPoolAndRedactsAccessCode() throws {
        let plain = CliAccountUpsertInput(engine: .agy, name: "原生")
        let plainObj = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(plain)) as? [String: Any])
        XCTAssertNil(plainObj["agyPool"])

        let poolInput = CliAgyPoolInput(gatewayUrl: "https://pool.example.test", accessCode: "  secret-code-1  ", importLocal: false)
        XCTAssertFalse(String(describing: poolInput).contains("secret-code-1"))
        XCTAssertFalse(String(reflecting: poolInput).contains("secret-code-1"))

        let withPool = CliAccountUpsertInput(engine: .agy, name: "团队池", agyPool: poolInput, team: true)
        let poolObj = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(withPool)) as? [String: Any])
        let encodedPool = try XCTUnwrap(poolObj["agyPool"] as? [String: Any])
        XCTAssertEqual(encodedPool["gatewayUrl"] as? String, "https://pool.example.test")
        XCTAssertEqual(encodedPool["accessCode"] as? String, "secret-code-1")
        XCTAssertNil(encodedPool["importLocal"])

        let imported = CliAgyPoolInput(gatewayUrl: "https://pool.example.test", importLocal: true)
        let importedObj = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(imported)) as? [String: Any])
        XCTAssertEqual(importedObj["importLocal"] as? Bool, true)
        XCTAssertNil(importedObj["accessCode"])
    }

    @MainActor
    func testAccountCatalogFingerprintDetectsPoolUrlChange() {
        let acc1 = CliAccountView(
            id: "acc_pool",
            engine: .agy,
            name: "池A",
            continuationKey: "agy:pool",
            status: .ok,
            agyPool: CliAgyPool(gatewayUrl: "https://a.example.test")
        )
        let acc2 = CliAccountView(
            id: "acc_pool",
            engine: .agy,
            name: "池A",
            continuationKey: "agy:pool",
            status: .ok,
            agyPool: CliAgyPool(gatewayUrl: "https://b.example.test")
        )
        XCTAssertEqual(CliAgentsModel.changedAccountEngines(previous: [acc1], next: [acc1]), [])
        XCTAssertEqual(CliAgentsModel.changedAccountEngines(previous: [acc1], next: [acc2]), [.agy])
    }

    // MARK: - Status & Action Rules

    func testPoolStatusAndActionMappingMatchesWeb() {
        func poolAccount(_ status: CliAccountStatus, detail: String? = nil) -> CliAccountView {
            CliAccountView(
                id: "acc_pool",
                engine: .agy,
                name: "团队账号池",
                status: status,
                statusDetail: detail,
                agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test")
            )
        }

        // Healthy
        XCTAssertNil(CliAgyPool.status(for: poolAccount(.ok)))
        XCTAssertEqual(CliAgyPool.action(for: poolAccount(.ok)), .none)

        // Ok with quota exhausted
        let exhausted = CliAgyPool.status(for: poolAccount(.ok, detail: "账号池额度已用尽，请稍后重试"))
        XCTAssertEqual(exhausted, CliAgyPoolStatus(label: "额度用尽", tone: .warn, action: .none))

        // Revoked / identity mismatch / generic unauth
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.unauth, detail: "账号池令牌已失效，请重新接入")),
            CliAgyPoolStatus(label: "令牌失效", tone: .danger, action: .reconnect)
        )
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.unauth, detail: "身份不匹配")),
            CliAgyPoolStatus(label: "令牌失效", tone: .danger, action: .reconnect)
        )
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.unauth)),
            CliAgyPoolStatus(label: "令牌失效", tone: .danger, action: .reconnect)
        )

        // Needs local AGY login
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.unauth, detail: "需要先登录本机 Antigravity")),
            CliAgyPoolStatus(label: "需登录本机", tone: .warn, action: .loginLocal)
        )

        // Not connected / conflict
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.conflict, detail: "账号池未接入，请重新接入")),
            CliAgyPoolStatus(label: "未接入", tone: .danger, action: .reconnect)
        )
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.conflict)),
            CliAgyPoolStatus(label: "未接入", tone: .danger, action: .reconnect)
        )

        // Missing AGY CLI -> reconnect opens pool setup which auto-installs AGY
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.missing, detail: "未安装 Antigravity CLI")),
            CliAgyPoolStatus(label: "未安装 AGY", tone: .warn, action: .reconnect)
        )
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.missing)),
            CliAgyPoolStatus(label: "未安装 AGY", tone: .warn, action: .reconnect)
        )

        // Unreachable / unknown
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.unknown, detail: "账号池无法连接")),
            CliAgyPoolStatus(label: "不可达", tone: .warn, action: .none)
        )
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.unknown, detail: "心跳超时")),
            CliAgyPoolStatus(label: "不可达", tone: .warn, action: .none)
        )
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.unknown)),
            CliAgyPoolStatus(label: "不可达", tone: .warn, action: .none)
        )
        XCTAssertEqual(
            CliAgyPool.status(for: poolAccount(.unknown, detail: "网关维护中")),
            CliAgyPoolStatus(label: "网关维护中", tone: .warn, action: .none)
        )

        // Non-pool account returns nil / .none
        let regular = CliAccountView(id: "default:agy", engine: .agy, name: "默认", status: .unauth)
        XCTAssertNil(CliAgyPool.status(for: regular))
        XCTAssertEqual(CliAgyPool.action(for: regular), .none)
    }

    func testNewSessionAccountIssueMatchesWeb() {
        let pool = CliAgyPool(gatewayUrl: "https://pool.example.test")
        XCTAssertEqual(
            CliAgyPool.newSessionIssue(
                engineLabel: "Antigravity CLI",
                account: CliAccountView(id: "p1", engine: .agy, name: "团队账号池", status: .unauth, statusDetail: "账号池令牌已失效", agyPool: pool)
            ),
            CliNewSessionAccountIssue(message: "Antigravity CLI「团队账号池」令牌失效", actionLabel: "重新接入")
        )
        XCTAssertEqual(
            CliAgyPool.newSessionIssue(
                engineLabel: "Antigravity CLI",
                account: CliAccountView(id: "p1", engine: .agy, name: "团队账号池", status: .unauth, statusDetail: "需要先登录本机 Antigravity", agyPool: pool)
            ),
            CliNewSessionAccountIssue(message: "Antigravity CLI「团队账号池」需登录本机", actionLabel: "登录本机")
        )
        XCTAssertEqual(
            CliAgyPool.newSessionIssue(
                engineLabel: "Antigravity CLI",
                account: CliAccountView(id: "p1", engine: .agy, name: "团队账号池", status: .missing, statusDetail: "未安装 Antigravity CLI", agyPool: pool)
            ),
            CliNewSessionAccountIssue(message: "Antigravity CLI「团队账号池」未安装 AGY", actionLabel: "重新接入")
        )
        XCTAssertEqual(
            CliAgyPool.newSessionIssue(
                engineLabel: "Antigravity CLI",
                account: CliAccountView(id: "p1", engine: .agy, name: "团队账号池", status: .conflict, statusDetail: "账号池未接入，请重新接入", agyPool: pool)
            ),
            CliNewSessionAccountIssue(message: "Antigravity CLI「团队账号池」未接入", actionLabel: "重新接入")
        )
        XCTAssertNil(
            CliAgyPool.newSessionIssue(
                engineLabel: "Antigravity CLI",
                account: CliAccountView(id: "p1", engine: .agy, name: "团队账号池", status: .ok, statusDetail: "账号池额度已用尽", agyPool: pool)
            )
        )
        // Native & API accounts remain unchanged.
        XCTAssertEqual(
            CliAgyPool.newSessionIssue(
                engineLabel: "Antigravity CLI",
                account: CliAccountView(id: "default:agy", engine: .agy, name: "默认", status: .unauth)
            ),
            CliNewSessionAccountIssue(message: "Antigravity CLI「默认」未登录", actionLabel: "前往登录")
        )
        XCTAssertEqual(
            CliAgyPool.newSessionIssue(
                engineLabel: "Claude Code",
                account: CliAccountView(
                    id: "api1",
                    engine: .claude,
                    name: "中转",
                    status: .conflict,
                    statusDetail: "密钥不在这台电脑上",
                    api: CliAccountApi(baseUrl: "https://api.example.test", keyHint: "abcd")
                )
            ),
            CliNewSessionAccountIssue(message: "Claude Code「中转」密钥不在这台电脑上", actionLabel: "编辑配置")
        )
    }

    func testFormValidationMatchesWebRules() {
        // Missing URL
        XCTAssertEqual(
            CliAgyPool.validateForm(rawUrl: "  ", rawName: "", rawCode: "abc", editing: nil),
            .failure(.message("请输入账号池地址"))
        )
        // Non-HTTPS non-loopback
        XCTAssertEqual(
            CliAgyPool.validateForm(rawUrl: "http://pool.example.test", rawName: "", rawCode: "abc", editing: nil),
            .failure(.message("账号池地址必须是 HTTPS，本机回环地址可使用 HTTP"))
        )
        // Missing access code on create
        XCTAssertEqual(
            CliAgyPool.validateForm(rawUrl: "https://pool.example.test", rawName: "", rawCode: "", editing: nil),
            .failure(.message("请输入接入码，或使用本机已接入的账号池"))
        )
        // Invalid access code (whitespace)
        XCTAssertEqual(
            CliAgyPool.validateForm(rawUrl: "https://pool.example.test", rawName: "", rawCode: "bad code", editing: nil),
            .failure(.message("接入码仅支持英文可见字符，不能包含空白"))
        )
        // Create fills default name from host
        if case .success(let form) = CliAgyPool.validateForm(rawUrl: "https://POOL.EXAMPLE.TEST:443/", rawName: "", rawCode: " code-1 ", editing: nil) {
            XCTAssertEqual(form.gatewayUrl, "https://pool.example.test")
            XCTAssertEqual(form.name, "pool.example.test")
            XCTAssertEqual(form.accessCode, "code-1")
            XCTAssertFalse(form.metadataOnly)
        } else {
            XCTFail("expected valid create form")
        }

        let healthy = CliAccountView(
            id: "acc_1",
            engine: .agy,
            name: "原名",
            status: .ok,
            agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test")
        )
        // Healthy edit without URL or code change -> metadataOnly fast path
        if case .success(let form) = CliAgyPool.validateForm(rawUrl: "https://pool.example.test/", rawName: "新名", rawCode: "", editing: healthy) {
            XCTAssertTrue(form.metadataOnly)
            XCTAssertNil(form.accessCode)
        } else {
            XCTFail("expected metadataOnly fast path")
        }
        // URL changed on edit without code -> rejected
        XCTAssertEqual(
            CliAgyPool.validateForm(rawUrl: "https://other.example.test", rawName: "新名", rawCode: "", editing: healthy),
            .failure(.message("请输入接入码，或使用本机已接入的账号池"))
        )
        // Unhealthy edit without URL change and without code -> runs 5-step flow (e.g. missing AGY / local login)
        let missingAgy = CliAccountView(
            id: "acc_1",
            engine: .agy,
            name: "原名",
            status: .missing,
            statusDetail: "未安装 Antigravity CLI",
            agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test")
        )
        if case .success(let form) = CliAgyPool.validateForm(rawUrl: "https://pool.example.test", rawName: "原名", rawCode: "", editing: missingAgy) {
            XCTAssertFalse(form.metadataOnly)
            XCTAssertNil(form.accessCode)
        } else {
            XCTFail("expected 5-step reconnect path for missing AGY")
        }
    }

    // MARK: - Client Endpoints

    func testClientAccountSupportAndScanAgyPool() async throws {
        let stub = StubCore()
        stub.handle { req in
            switch req.path {
            case "/api/cli-agents/accounts":
                return .json(["accounts": [], "api": true, "shell": false, "pool": true])
            case "/api/cli-agents/accounts/pool-scan":
                return .json(["available": true, "gatewayUrl": "https://POOL.EXAMPLE.TEST:443/", "added": false])
            case "/api/cli-agents/accounts/upsert":
                return .json([
                    "account": [
                        "id": "acc_pool_1",
                        "engine": "agy",
                        "name": "团队池",
                        "builtIn": false,
                        "isDefault": false,
                        "sharedHome": false,
                        "continuationKey": "agy:pool:1",
                        "dirLabel": "",
                        "status": "ok",
                        "agyPool": ["gatewayUrl": "https://pool.example.test"],
                        "team": true,
                    ] as [String: Any]
                ])
            default:
                return .json(["error": "unexpected"], status: 404)
            }
        }
        let client = stub.client()

        let support = try await client.cliAccountSupport(deviceId: "dev1")
        XCTAssertTrue(support.api)
        XCTAssertFalse(support.shell)
        XCTAssertTrue(support.pool)

        let scanned = try await client.cliScanAgyPool(deviceId: "dev1")
        XCTAssertEqual(scanned, CliAgyPoolLocalImport(available: true, gatewayUrl: "https://pool.example.test", added: false))
        let scanReq = try XCTUnwrap(stub.recorded("/api/cli-agents/accounts/pool-scan").first)
        XCTAssertEqual(scanReq.method, "POST")
        XCTAssertEqual(scanReq.json["deviceId"] as? String, "dev1")

        let saved = try await client.cliUpsertAccount(
            deviceId: "dev1",
            input: CliAccountUpsertInput(
                engine: .agy,
                name: "团队池",
                agyPool: CliAgyPoolInput(gatewayUrl: "https://pool.example.test", accessCode: "once-code"),
                team: true
            )
        )
        XCTAssertEqual(saved.agyPool?.gatewayUrl, "https://pool.example.test")
        let upsertReq = try XCTUnwrap(stub.recorded("/api/cli-agents/accounts/upsert").first)
        let poolBody = try XCTUnwrap(upsertReq.json["agyPool"] as? [String: Any])
        XCTAssertEqual(poolBody["gatewayUrl"] as? String, "https://pool.example.test")
        XCTAssertEqual(poolBody["accessCode"] as? String, "once-code")
    }

    func testClientScanAgyPoolRejectsInvalidGatewayUrl() async {
        let stub = StubCore()
        stub.handle { _ in
            .json(["available": true, "gatewayUrl": "http://pool.example.test", "added": false])
        }
        let client = stub.client()
        do {
            _ = try await client.cliScanAgyPool(deviceId: "dev1")
            XCTFail("expected decoding error for non-HTTPS non-loopback gatewayUrl")
        } catch let error as CoreError {
            XCTAssertEqual(error.kind, .decoding)
        } catch {
            XCTFail("unexpected error: \(error)")
        }
    }

    // MARK: - 5-Step Connector State Machine

    @MainActor
    func testConnectorHappyPathInstallsAgyAndClearsAccessCode() async {
        final class Counter: @unchecked Sendable {
            var installCount = 0
            var upsertInputs: [CliAccountUpsertInput] = []
            var refreshAccountsCount = 0
            var refreshImportCount = 0
        }
        let counter = Counter()
        var consumedCalled = 0

        let deps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                [CliHarnessStatus(engine: .agy, installed: false, version: nil, canInstall: true, canUpgrade: false, running: 0)]
            },
            installAgy: {
                counter.installCount += 1
                return CliHarnessStatus(engine: .agy, installed: true, version: "1.2.3", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { accountId in
                if accountId == CliAgyPool.defaultAgyAccountId {
                    return [CliAccountView(id: accountId, engine: .agy, name: "默认", status: .ok)]
                }
                return [CliAccountView(id: accountId, engine: .agy, name: "团队池", status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))]
            },
            upsertAccount: { input in
                counter.upsertInputs.append(input)
                return CliAccountView(id: "acc_pool_1", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in
                CliModelCatalog(models: [
                    CliModelOption(id: "m1", label: "Model 1"),
                    CliModelOption(id: "m2", label: "Model 2"),
                ])
            },
            fetchAccounts: {
                [CliAccountView(id: "acc_pool_1", engine: .agy, name: "团队池", status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))]
            },
            scanPoolImport: {
                CliAgyPoolLocalImport(available: true, gatewayUrl: "https://pool.example.test", added: true)
            },
            onAccountsUpdated: { _ in counter.refreshAccountsCount += 1 },
            onPoolImportUpdated: { _ in counter.refreshImportCount += 1 }
        )

        let connector = CliAgyPoolConnector(dependencies: deps) {
            consumedCalled += 1
        }
        connector.start(
            mode: .code,
            gatewayUrl: "https://pool.example.test",
            accountName: "团队池",
            team: true,
            accessCode: "one-time-secret"
        )
        await connector.waitForCurrentStep()

        XCTAssertFalse(connector.isRunning)
        XCTAssertFalse(connector.hasPendingAccessCode)
        XCTAssertEqual(consumedCalled, 1)
        XCTAssertEqual(counter.installCount, 1)
        XCTAssertEqual(counter.upsertInputs.count, 1)
        XCTAssertEqual(counter.upsertInputs.first?.agyPool?.accessCode, "one-time-secret")
        XCTAssertEqual(counter.refreshAccountsCount, 1)

        await connector.waitForBackgroundScan()
        XCTAssertEqual(counter.refreshImportCount, 1)

        let state = connector.progress
        XCTAssertEqual(state?.done, true)
        XCTAssertEqual(state?.modelCount, 2)
        XCTAssertEqual(state?.accountId, "acc_pool_1")
        XCTAssertEqual(state?.steps.map(\.status), [.done, .done, .done, .done, .done])
        XCTAssertEqual(state?.steps[0].detail, "v1.2.3")
        XCTAssertEqual(state?.steps[2].detail, "已注册")
        XCTAssertEqual(state?.steps[4].detail, "2 个模型")
        XCTAssertEqual(state?.stepAccessibilityLabel(at: 4), "第 5 步，共 5 步，读取模型列表，已完成，2 个模型")
    }

    @MainActor
    func testConnectorPausesForLocalLoginAndResumesOnce() async {
        final class Counter: @unchecked Sendable {
            var upsertCount = 0
            var installCheckCount = 0
        }
        let counter = Counter()

        let deps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                counter.installCheckCount += 1
                return [CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                XCTFail("should not install when already installed")
                return CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { accountId in
                if accountId == CliAgyPool.defaultAgyAccountId {
                    return [CliAccountView(id: accountId, engine: .agy, name: "默认", status: .unauth)]
                }
                return [CliAccountView(id: accountId, engine: .agy, name: "团队池", status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))]
            },
            upsertAccount: { input in
                counter.upsertCount += 1
                return CliAccountView(id: "acc_pool_2", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in
                CliModelCatalog(models: [CliModelOption(id: "m1", label: "Model 1")])
            }
        )

        let connector = CliAgyPoolConnector(dependencies: deps)
        connector.start(mode: .importLocal, gatewayUrl: "https://pool.example.test", accountName: "pool.example.test", team: true)
        await connector.waitForCurrentStep()

        XCTAssertFalse(connector.isRunning)
        XCTAssertEqual(connector.progress?.needsLogin, true)
        XCTAssertEqual(connector.progress?.steps[0].status, .done)
        XCTAssertEqual(connector.progress?.steps[1].status, .running)
        XCTAssertEqual(connector.progress?.steps[1].detail, "需要先登录本机 Antigravity")
        XCTAssertEqual(counter.upsertCount, 0)

        // Simulate both push and poll signalling login success: only the first resumes.
        XCTAssertTrue(connector.resumeAfterLocalLogin())
        XCTAssertFalse(connector.resumeAfterLocalLogin())
        await connector.waitForCurrentStep()

        XCTAssertEqual(counter.installCheckCount, 1)
        XCTAssertEqual(counter.upsertCount, 1)
        XCTAssertEqual(connector.progress?.done, true)
        XCTAssertEqual(connector.progress?.needsLogin, false)
        XCTAssertEqual(connector.progress?.steps[1].detail, "已登录")
        XCTAssertEqual(connector.progress?.steps[2].label, "导入本机账号池")
        XCTAssertEqual(connector.progress?.steps[2].detail, "已导入")
    }

    @MainActor
    func testRetryAfterRegisterNeverReRegistersOneTimeCode() async {
        final class State: @unchecked Sendable {
            var upsertCount = 0
            var heartbeatAttempts = 0
            var modelsAttempts = 0
        }
        let state = State()

        let deps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                [CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { accountId in
                if accountId == CliAgyPool.defaultAgyAccountId {
                    return [CliAccountView(id: accountId, engine: .agy, name: "默认", status: .ok)]
                }
                state.heartbeatAttempts += 1
                if state.heartbeatAttempts == 1 {
                    return [CliAccountView(id: accountId, engine: .agy, name: "团队池", status: .unknown, statusDetail: "账号池无法连接", agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))]
                }
                return [CliAccountView(id: accountId, engine: .agy, name: "团队池", status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))]
            },
            upsertAccount: { input in
                state.upsertCount += 1
                return CliAccountView(id: "acc_saved", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in
                state.modelsAttempts += 1
                if state.modelsAttempts == 1 {
                    return CliModelCatalog(models: [])
                }
                return CliModelCatalog(models: [CliModelOption(id: "m1", label: "M1")])
            }
        )

        let connector = CliAgyPoolConnector(dependencies: deps)
        connector.start(mode: .code, gatewayUrl: "https://pool.example.test", accountName: "团队池", team: true, accessCode: "once-only")
        await connector.waitForCurrentStep()

        // Failed at step 4 (heartbeat), account already saved, access code already wiped.
        XCTAssertEqual(connector.progress?.failedStep, .heartbeat)
        XCTAssertEqual(connector.progress?.accountId, "acc_saved")
        XCTAssertEqual(connector.progress?.canRetry, true)
        XCTAssertEqual(connector.progress?.canBackToForm, false)
        XCTAssertFalse(connector.hasPendingAccessCode)
        XCTAssertEqual(state.upsertCount, 1)

        // Retry from step 4 -> succeeds heartbeat, fails step 5 (models).
        connector.retry()
        await connector.waitForCurrentStep()
        XCTAssertEqual(state.upsertCount, 1)
        XCTAssertEqual(state.heartbeatAttempts, 2)
        XCTAssertEqual(connector.progress?.failedStep, .models)

        // Retry from step 5 -> succeeds models, never calls upsert or heartbeat again.
        connector.retry()
        await connector.waitForCurrentStep()
        XCTAssertEqual(state.upsertCount, 1)
        XCTAssertEqual(state.heartbeatAttempts, 2)
        XCTAssertEqual(state.modelsAttempts, 2)
        XCTAssertEqual(connector.progress?.done, true)
    }

    @MainActor
    func testCancelledOrSupersededRunNeverMutatesCurrentState() async {
        final class Gate: @unchecked Sendable {
            private let lock = NSLock()
            private var continuations: [CheckedContinuation<Void, Never>] = []
            func wait() async {
                await withCheckedContinuation { cont in
                    lock.withLock { continuations.append(cont) }
                }
            }
            func releaseAll() {
                let items = lock.withLock {
                    let copy = continuations
                    continuations.removeAll()
                    return copy
                }
                for c in items { c.resume() }
            }
        }
        let gate = Gate()

        let deps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                await gate.wait()
                return [CliHarnessStatus(engine: .agy, installed: true, version: "1.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                CliHarnessStatus(engine: .agy, installed: true, version: "1.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { id in
                [CliAccountView(id: id, engine: .agy, name: "默认", status: .ok)]
            },
            upsertAccount: { input in
                CliAccountView(id: "acc_1", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in
                CliModelCatalog(models: [CliModelOption(id: "m1", label: "M1")])
            }
        )

        let connector = CliAgyPoolConnector(dependencies: deps)
        connector.start(mode: .code, gatewayUrl: "https://pool.example.test", accountName: "旧流程", team: true, accessCode: "secret-old")
        await Task.yield()
        XCTAssertTrue(connector.isRunning)

        // Cancel while step 1 is suspended in-flight.
        connector.cancel()
        XCTAssertNil(connector.progress)
        XCTAssertFalse(connector.isRunning)
        XCTAssertFalse(connector.hasPendingAccessCode)

        // Let the old suspended call finish; it must NOT mutate progress or isRunning.
        gate.releaseAll()
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertNil(connector.progress)
        XCTAssertFalse(connector.isRunning)
    }

    @MainActor
    func testRestartingFlowIsolatesSupersededRun() async {
        final class Gate: @unchecked Sendable {
            private let lock = NSLock()
            private var callCount = 0
            private var firstContinuation: CheckedContinuation<Void, Never>?
            func enterFirstOrPass() async -> Bool {
                let isFirst = lock.withLock { () -> Bool in
                    callCount += 1
                    return callCount == 1
                }
                if isFirst {
                    await withCheckedContinuation { cont in
                        lock.withLock { firstContinuation = cont }
                    }
                    return true
                }
                return false
            }
            func releaseFirst() {
                let cont = lock.withLock { () -> CheckedContinuation<Void, Never>? in
                    defer { firstContinuation = nil }
                    return firstContinuation
                }
                cont?.resume()
            }
        }
        let gate = Gate()

        let deps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                let wasFirst = await gate.enterFirstOrPass()
                if wasFirst {
                    throw CoreError(kind: .network, message: "旧流程失败")
                }
                return [CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { id in
                [CliAccountView(id: id, engine: .agy, name: "新池", status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://new.example.test"))]
            },
            upsertAccount: { input in
                CliAccountView(id: "acc_new", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://new.example.test"))
            },
            fetchModels: { _ in
                CliModelCatalog(models: [CliModelOption(id: "m1", label: "M1")])
            }
        )

        let connector = CliAgyPoolConnector(dependencies: deps)
        connector.start(mode: .code, gatewayUrl: "https://old.example.test", accountName: "旧池", team: true, accessCode: "old-code")
        await Task.yield()

        // Start a brand-new flow while run 1 is still suspended.
        connector.start(mode: .code, gatewayUrl: "https://new.example.test", accountName: "新池", team: true, accessCode: "new-code")
        await connector.waitForCurrentStep()
        XCTAssertEqual(connector.progress?.accountName, "新池")
        XCTAssertEqual(connector.progress?.done, true)

        // Release run 1 (which throws an error): it must NOT overwrite run 2's completed state.
        gate.releaseFirst()
        try? await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(connector.progress?.accountName, "新池")
        XCTAssertEqual(connector.progress?.done, true)
        XCTAssertNil(connector.progress?.failedStep)
    }

    @MainActor
    func testRegisterFailureRetainsAccessCodeForRetryAndNeverReRegistersAfterSuccess() async {
        final class State: @unchecked Sendable {
            var upsertCodes: [String?] = []
            var heartbeatAttempts = 0
        }
        let state = State()
        var consumedCount = 0

        let deps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                [CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { id in
                if id == CliAgyPool.defaultAgyAccountId {
                    return [CliAccountView(id: id, engine: .agy, name: "默认", status: .ok)]
                }
                state.heartbeatAttempts += 1
                if state.heartbeatAttempts == 1 {
                    return [CliAccountView(id: id, engine: .agy, name: "团队池", status: .unknown, statusDetail: "心跳超时", agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))]
                }
                return [CliAccountView(id: id, engine: .agy, name: "团队池", status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))]
            },
            upsertAccount: { input in
                state.upsertCodes.append(input.agyPool?.accessCode)
                if state.upsertCodes.count == 1 {
                    throw CoreError(kind: .network, message: "账号池无法连接")
                }
                return CliAccountView(id: "acc_saved", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in CliModelCatalog(models: [CliModelOption(id: "m1", label: "M1")]) }
        )

        let connector = CliAgyPoolConnector(dependencies: deps) {
            consumedCount += 1
        }
        connector.start(mode: .code, gatewayUrl: "https://pool.example.test", accountName: "团队池", team: true, accessCode: "once-secret-1")
        await connector.waitForCurrentStep()

        // 1) First upsert fails -> access code stays in memory and input, can retry and can return to form.
        XCTAssertEqual(state.upsertCodes, ["once-secret-1"])
        XCTAssertEqual(consumedCount, 0)
        XCTAssertTrue(connector.hasPendingAccessCode)
        XCTAssertEqual(connector.progress?.failedStep, .register)
        XCTAssertEqual(connector.progress?.steps[2].detail, "账号池无法连接")
        XCTAssertEqual(connector.progress?.canRetry, true)
        XCTAssertEqual(connector.progress?.canBackToForm, true)
        XCTAssertNil(connector.progress?.accountId)

        // 2) Retry sends the same access code -> upsert succeeds, access code is immediately wiped, then heartbeat fails.
        connector.retry()
        await connector.waitForCurrentStep()

        XCTAssertEqual(state.upsertCodes, ["once-secret-1", "once-secret-1"])
        XCTAssertEqual(consumedCount, 1)
        XCTAssertFalse(connector.hasPendingAccessCode)
        XCTAssertEqual(connector.progress?.failedStep, .heartbeat)
        XCTAssertEqual(connector.progress?.accountId, "acc_saved")
        XCTAssertEqual(connector.progress?.canRetry, true)
        XCTAssertEqual(connector.progress?.canBackToForm, false)

        // 3) Retry after heartbeat failure -> upsert is NEVER called again; flow finishes cleanly.
        connector.retry()
        await connector.waitForCurrentStep()

        XCTAssertEqual(state.upsertCodes, ["once-secret-1", "once-secret-1"])
        XCTAssertEqual(state.heartbeatAttempts, 2)
        XCTAssertEqual(consumedCount, 1)
        XCTAssertFalse(connector.hasPendingAccessCode)
        XCTAssertEqual(connector.progress?.done, true)
        XCTAssertEqual(connector.progress?.modelCount, 1)
    }

    @MainActor
    func testEditAndPreRegisterFailuresAllowRetryOrBackToFormAndCancelWipesCode() async {
        final class State: @unchecked Sendable {
            var upsertCodes: [String?] = []
            var installAttempts = 0
            var importAttempts = 0
        }
        let state = State()
        var consumedCount = 0

        // 1) Editing an existing pool account fails at register: allows both retry and backToForm, keeps code until success or cancel/backToForm.
        let editDeps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                [CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { id in
                [CliAccountView(id: id, engine: .agy, name: "团队池", status: .ok, agyPool: id == "acc_existing" ? CliAgyPool(gatewayUrl: "https://pool.example.test") : nil)]
            },
            upsertAccount: { input in
                state.upsertCodes.append(input.agyPool?.accessCode)
                if state.upsertCodes.count <= 2 {
                    throw CoreError(kind: .network, message: "请求超时")
                }
                return CliAccountView(id: "acc_existing", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in CliModelCatalog(models: [CliModelOption(id: "m1", label: "M1")]) }
        )

        let connector = CliAgyPoolConnector(dependencies: editDeps) {
            consumedCount += 1
        }
        connector.start(mode: .code, gatewayUrl: "https://pool.example.test", accountName: "团队池", team: true, accessCode: "once-edit-1", existingId: "acc_existing")
        await connector.waitForCurrentStep()
        XCTAssertEqual(state.upsertCodes, ["once-edit-1"])
        XCTAssertEqual(consumedCount, 0)
        XCTAssertTrue(connector.hasPendingAccessCode)
        XCTAssertEqual(connector.progress?.failedStep, .register)
        XCTAssertEqual(connector.progress?.accountId, "acc_existing")
        XCTAssertEqual(connector.progress?.canRetry, true)
        XCTAssertEqual(connector.progress?.canBackToForm, true)

        // Returning to form clears connector's in-flight state (form input preserves code until user cancels/submits).
        connector.backToForm()
        XCTAssertNil(connector.progress)
        XCTAssertFalse(connector.hasPendingAccessCode)

        // Restart edit, fail once, retry with same code and succeed.
        connector.start(mode: .code, gatewayUrl: "https://pool.example.test", accountName: "团队池", team: true, accessCode: "once-edit-2", existingId: "acc_existing")
        await connector.waitForCurrentStep()
        XCTAssertEqual(connector.progress?.failedStep, .register)
        XCTAssertEqual(connector.progress?.canRetry, true)
        XCTAssertEqual(connector.progress?.canBackToForm, true)
        XCTAssertTrue(connector.hasPendingAccessCode)

        connector.retry()
        await connector.waitForCurrentStep()
        XCTAssertEqual(state.upsertCodes, ["once-edit-1", "once-edit-2", "once-edit-2"])
        XCTAssertEqual(consumedCount, 1)
        XCTAssertFalse(connector.hasPendingAccessCode)
        XCTAssertEqual(connector.progress?.done, true)

        // 2) Failure BEFORE register (step 1 install): access code stays for retry, and cancel() wipes it.
        let preRegisterDeps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                [CliHarnessStatus(engine: .agy, installed: false, version: nil, canInstall: true, canUpgrade: false, running: 0)]
            },
            installAgy: {
                state.installAttempts += 1
                if state.installAttempts <= 2 {
                    throw CoreError(kind: .network, message: "安装暂时失败")
                }
                return CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { id in
                [CliAccountView(id: id, engine: .agy, name: "默认", status: .ok, agyPool: id == "acc_ok" ? CliAgyPool(gatewayUrl: "https://pool.example.test") : nil)]
            },
            upsertAccount: { input in
                state.upsertCodes.append(input.agyPool?.accessCode)
                return CliAccountView(id: "acc_ok", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in CliModelCatalog(models: [CliModelOption(id: "m1", label: "M1")]) }
        )
        let preConnector = CliAgyPoolConnector(dependencies: preRegisterDeps)
        preConnector.start(mode: .code, gatewayUrl: "https://pool.example.test", accountName: "团队池", team: true, accessCode: "once-pre-cancel")
        await preConnector.waitForCurrentStep()
        XCTAssertEqual(preConnector.progress?.failedStep, .install)
        XCTAssertEqual(preConnector.progress?.canRetry, true)
        XCTAssertEqual(preConnector.progress?.canBackToForm, true)
        XCTAssertTrue(preConnector.hasPendingAccessCode)
        preConnector.cancel()
        XCTAssertFalse(preConnector.hasPendingAccessCode)
        XCTAssertNil(preConnector.progress)

        preConnector.start(mode: .code, gatewayUrl: "https://pool.example.test", accountName: "团队池", team: true, accessCode: "once-pre-retry")
        await preConnector.waitForCurrentStep()
        XCTAssertEqual(preConnector.progress?.failedStep, .install)
        XCTAssertTrue(preConnector.hasPendingAccessCode)
        preConnector.retry()
        await preConnector.waitForCurrentStep()
        XCTAssertEqual(preConnector.progress?.done, true)
        XCTAssertFalse(preConnector.hasPendingAccessCode)
        XCTAssertEqual(state.upsertCodes.last, "once-pre-retry")

        // 3) Local import mode register failure remains retryable and allows backToForm.
        let importDeps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                [CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { id in
                [CliAccountView(id: id, engine: .agy, name: "默认", status: .ok, agyPool: id == "acc_imp" ? CliAgyPool(gatewayUrl: "https://pool.example.test") : nil)]
            },
            upsertAccount: { input in
                state.importAttempts += 1
                if state.importAttempts == 1 {
                    throw CoreError(kind: .network, message: "临时错误")
                }
                return CliAccountView(id: "acc_imp", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in CliModelCatalog(models: [CliModelOption(id: "m1", label: "M1")]) }
        )
        let importConnector = CliAgyPoolConnector(dependencies: importDeps)
        importConnector.start(mode: .importLocal, gatewayUrl: "https://pool.example.test", accountName: "pool.example.test", team: true)
        await importConnector.waitForCurrentStep()
        XCTAssertEqual(importConnector.progress?.failedStep, .register)
        XCTAssertEqual(importConnector.progress?.canRetry, true)
        XCTAssertEqual(importConnector.progress?.canBackToForm, true)
        importConnector.retry()
        await importConnector.waitForCurrentStep()
        XCTAssertEqual(importConnector.progress?.done, true)
        XCTAssertEqual(state.importAttempts, 2)
    }

    @MainActor
    func testDoneDoesNotWaitForBackgroundScanAndCancelBlocksBothBackgroundTasks() async {
        final class AsyncGate: @unchecked Sendable {
            private let lock = NSLock()
            private var continuations: [CheckedContinuation<Void, Never>] = []
            private var entered = 0
            func wait() async {
                await withCheckedContinuation { cont in
                    lock.withLock {
                        entered += 1
                        continuations.append(cont)
                    }
                }
            }
            var enteredCount: Int { lock.withLock { entered } }
            func releaseAll() {
                let items = lock.withLock {
                    let copy = continuations
                    continuations.removeAll()
                    return copy
                }
                for c in items { c.resume() }
            }
        }

        // Part A: Failure-branch background refreshAccounts must not commit after cancel.
        let failRefreshGate = AsyncGate()
        var committedAccounts: [[CliAccountView]] = []
        let failDeps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                [CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { id in
                if id == CliAgyPool.defaultAgyAccountId {
                    return [CliAccountView(id: id, engine: .agy, name: "默认", status: .ok)]
                }
                return [CliAccountView(id: id, engine: .agy, name: "池", status: .unknown, statusDetail: "不可达", agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))]
            },
            upsertAccount: { input in
                CliAccountView(id: "acc_saved", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in CliModelCatalog(models: []) },
            fetchAccounts: {
                await failRefreshGate.wait()
                return [CliAccountView(id: "stale_acc", engine: .agy, name: "旧数据", status: .ok)]
            },
            onAccountsUpdated: { list in
                committedAccounts.append(list)
            }
        )

        let failConnector = CliAgyPoolConnector(dependencies: failDeps)
        failConnector.start(mode: .code, gatewayUrl: "https://pool.example.test", accountName: "池", team: true, accessCode: "once")
        await failConnector.waitForCurrentStep()
        XCTAssertEqual(failConnector.progress?.failedStep, .heartbeat)

        for _ in 0..<20 where failRefreshGate.enteredCount == 0 {
            try? await Task.sleep(for: .milliseconds(5))
        }
        XCTAssertEqual(failRefreshGate.enteredCount, 1)
        failConnector.cancel()

        failRefreshGate.releaseAll()
        await failConnector.waitForBackgroundRefresh()
        try? await Task.sleep(for: .milliseconds(20))
        XCTAssertTrue(committedAccounts.isEmpty, "stale failure refresh must not commit accounts after cancel")

        // Part B: Step 5 marks done immediately without waiting for scanPoolImport; cancelling blocks late scan callback.
        let scanGate = AsyncGate()
        var successAccountsCount = 0
        var committedImports: [CliAgyPoolLocalImport] = []
        let scanDeps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                [CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { id in
                [CliAccountView(id: id, engine: .agy, name: "池", status: .ok, agyPool: id == "acc_ok" ? CliAgyPool(gatewayUrl: "https://pool.example.test") : nil)]
            },
            upsertAccount: { input in
                CliAccountView(id: "acc_ok", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in CliModelCatalog(models: [CliModelOption(id: "m1", label: "M1")]) },
            fetchAccounts: {
                [CliAccountView(id: "acc_ok", engine: .agy, name: "池", status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))]
            },
            scanPoolImport: {
                await scanGate.wait()
                return CliAgyPoolLocalImport(available: true, gatewayUrl: "https://stale.example.test", added: true)
            },
            onAccountsUpdated: { _ in
                successAccountsCount += 1
            },
            onPoolImportUpdated: { value in
                committedImports.append(value)
            }
        )

        let scanConnector = CliAgyPoolConnector(dependencies: scanDeps)
        scanConnector.start(mode: .importLocal, gatewayUrl: "https://pool.example.test", accountName: "池", team: true)
        await scanConnector.waitForCurrentStep()

        // Done must already be true even while scanPoolImport has not returned.
        XCTAssertFalse(scanConnector.isRunning)
        XCTAssertEqual(scanConnector.progress?.done, true)
        XCTAssertEqual(scanConnector.progress?.modelCount, 1)
        XCTAssertEqual(successAccountsCount, 1)
        XCTAssertTrue(committedImports.isEmpty)

        for _ in 0..<20 where scanGate.enteredCount == 0 {
            try? await Task.sleep(for: .milliseconds(5))
        }
        XCTAssertEqual(scanGate.enteredCount, 1)
        scanConnector.cancel()

        scanGate.releaseAll()
        await scanConnector.waitForBackgroundScan()
        try? await Task.sleep(for: .milliseconds(20))
        XCTAssertTrue(committedImports.isEmpty, "stale background scanPoolImport must not commit after cancel")
        XCTAssertNil(scanConnector.progress)

        // Part C: Background scan failure does not affect the done state.
        let failingScanDeps = CliAgyPoolConnectDependencies(
            fetchHarnesses: {
                [CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)]
            },
            installAgy: {
                CliHarnessStatus(engine: .agy, installed: true, version: "2.0.0", canInstall: true, canUpgrade: true, running: 0)
            },
            probeAccount: { id in
                [CliAccountView(id: id, engine: .agy, name: "池", status: .ok, agyPool: id == "acc_ok" ? CliAgyPool(gatewayUrl: "https://pool.example.test") : nil)]
            },
            upsertAccount: { input in
                CliAccountView(id: "acc_ok", engine: .agy, name: input.name, status: .ok, agyPool: CliAgyPool(gatewayUrl: "https://pool.example.test"))
            },
            fetchModels: { _ in CliModelCatalog(models: [CliModelOption(id: "m1", label: "M1")]) },
            fetchAccounts: { [] },
            scanPoolImport: {
                throw CoreError(kind: .network, message: "扫描超时")
            },
            onPoolImportUpdated: { value in
                committedImports.append(value)
            }
        )
        let failingScanConnector = CliAgyPoolConnector(dependencies: failingScanDeps)
        failingScanConnector.start(mode: .importLocal, gatewayUrl: "https://pool.example.test", accountName: "池", team: true)
        await failingScanConnector.waitForCurrentStep()
        await failingScanConnector.waitForBackgroundScan()
        XCTAssertEqual(failingScanConnector.progress?.done, true)
        XCTAssertNil(failingScanConnector.progress?.failedStep)
        XCTAssertTrue(committedImports.isEmpty)
    }
}
