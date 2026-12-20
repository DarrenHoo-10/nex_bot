import XCTest
@testable import NexClientKit

final class AuthTests: XCTestCase {
    func identityJSON(core: String = coreID, loginRequired: Bool = true, initialized: Bool = true, methods: [String] = ["password"], version: Int = 1) -> [String: Any] {
        ["version": version, "coreId": core, "mode": "connected", "loginRequired": loginRequired, "initialized": initialized, "loginMethods": methods]
    }
    func loginCore(core: String = coreID, respondCore: String = coreID, identity: [String: Any]? = nil) -> StubCore {
        let c = StubCore()
        c.handle { r in
            switch r.path {
            case "/api/client/identity": return .json(identity ?? self.identityJSON(core: core))
            case "/api/auth/start": return .json(["transactionId": "t1", "bindingToken": "b1", "stepId": "s1", "challenge": "password", "expiresAt": 1])
            case "/api/auth/respond": return .json(["token": "TOKEN", "coreId": respondCore, "sessionId": "sess", "expiresAt": 1_760_000_000_000])
            default: return .json(["ok": true])
            }
        }
        return c
    }
    func credential(_ core: StubCore, coreId: String = coreID) -> StoredCredential {
        StoredCredential(origin: core.origin.string, name: "Mac", token: "OLD", coreId: coreId, sessionId: "sess", expiresAt: 1)
    }
    func service(_ core: StubCore, saved: StoredCredential? = nil, override: CoreOrigin? = nil) -> (LoginService, InMemoryCredentialStore) {
        let store = InMemoryCredentialStore(saved)
        return (LoginService(store: store, session: core.session, overrideOrigin: override), store)
    }

    func testLoginSequenceAndPasswordNotStored() async throws {
        let core = loginCore()
        let (svc, store) = service(core)
        let conn = try await svc.login(origin: core.origin.string, name: "Mac", account: "a@b.c", password: " pw ")
        XCTAssertEqual(core.recorded().map(\.path), ["/api/client/identity", "/api/auth/start", "/api/auth/respond"])
        XCTAssertEqual(core.recorded("/api/auth/start")[0].json["account"] as? String, "a@b.c")
        let respond = core.recorded("/api/auth/respond")[0].json
        XCTAssertEqual(respond["password"] as? String, " pw ")
        XCTAssertEqual(respond["transactionId"] as? String, "t1"); XCTAssertEqual(respond["bindingToken"] as? String, "b1"); XCTAssertEqual(respond["stepId"] as? String, "s1")
        XCTAssertEqual(conn.credential.token, "TOKEN")
        let saved = try XCTUnwrap(store.load())
        XCTAssertEqual(saved.coreId, coreID); XCTAssertEqual(saved.name, "Mac")
        XCTAssertFalse(String(data: try JSONEncoder().encode(saved), encoding: .utf8)!.contains("pw"))
    }

    func testLoginRevokesIssuedSessionWhenCredentialCannotBeSaved() async throws {
        final class FailingStore: CredentialStore, @unchecked Sendable {
            func load() throws -> StoredCredential? { nil }
            func save(_ credential: StoredCredential) throws { throw CoreError(kind: .unsupported, message: "钥匙串错误 (-34018)") }
            func delete() throws {}
        }
        let core = loginCore()
        let svc = LoginService(store: FailingStore(), session: core.session)
        do { _ = try await svc.login(origin: core.origin.string, name: "n", account: "a", password: "p"); XCTFail() }
        catch let e as CoreError { XCTAssertEqual(e.message, "钥匙串错误 (-34018)") }
        XCTAssertEqual(core.recorded().map(\.path), ["/api/client/identity", "/api/auth/start", "/api/auth/respond", "/api/auth/logout"])
        let hasSaved = await svc.hasSavedLogin
        XCTAssertFalse(hasSaved)
    }

    func testLoginRejectsCoreChangeAndBadIdentities() async throws {
        let changed = loginCore(respondCore: "other")
        let (svc, store) = service(changed)
        do { _ = try await svc.login(origin: changed.origin.string, name: "n", account: "a", password: "p"); XCTFail() }
        catch let e as CoreError { XCTAssertEqual(e.message, "Core 身份在登录期间发生变化") }
        XCTAssertNil(try store.load())
        for (identity, message) in [(identityJSON(version: 2), "Core 不支持客户端协议 v1"), (identityJSON(loginRequired: false), "后端须启用 NexorAI 账号登录"),
                                    (identityJSON(methods: ["one-time-code"]), "后端须启用 NexorAI 账号登录"), (identityJSON(initialized: false), "后端尚未关联账号，请先在服务器运行 init 完成初始化")] {
            let core = loginCore(identity: identity)
            do { _ = try await service(core).0.login(origin: core.origin.string, name: "n", account: "a", password: "p"); XCTFail() }
            catch let e as CoreError { XCTAssertEqual(e.message, message) }
            XCTAssertEqual(core.recorded().map(\.path), ["/api/client/identity"])
        }
    }

    func testPlainHTTPLoginRequiresPrivateHost() async throws {
        let core = loginCore()
        // The stub origin is HTTPS; build an http public origin check through discover on a stub-host http origin.
        let publicHTTP = CoreOrigin(unchecked: "http://\(core.host)")
        do { _ = try await service(core).0.discover(origin: publicHTTP); XCTFail() }
        catch let e as CoreError { XCTAssertTrue(e.message.contains("HTTPS")) }
    }

    func testBootstrapRepointAndResumeRequiresIdentity() async throws {
        let core = loginCore()
        let old = StoredCredential(origin: "https://old.example.com", name: "Mac", token: "OLD", coreId: coreID, sessionId: "s", expiresAt: 1)
        let (svc, store) = service(core, saved: old, override: core.origin)
        let defaults = await svc.bootstrap(deviceName: "x")
        XCTAssertEqual(defaults.origin, core.origin.string); XCTAssertTrue(defaults.hasSavedLogin)
        XCTAssertEqual(try store.load()?.origin, core.origin.string)
        core.handle { r in r.path == "/api/client/identity" ? .json(self.identityJSON()) : .json(["authenticated": true, "coreId": coreID, "sessionId": "s", "expiresAt": 99]) }
        let conn = try await svc.resume()
        XCTAssertEqual(core.recorded().map(\.path), ["/api/client/identity", "/api/session"])
        XCTAssertNil(core.recorded("/api/client/identity")[0].headers["Authorization"], "token is not sent before identity is verified")
        XCTAssertEqual(core.recorded("/api/session")[0].json["token"] as? String, "OLD")
        XCTAssertEqual(conn.credential.expiresAt, 99)
    }

    func testResumeSkipsIdentityOnHTTPSOrigin() async throws {
        let core = StubCore()
        core.handle { _ in .json(["authenticated": true, "coreId": coreID, "sessionId": "sess", "expiresAt": 5]) }
        let (svc, _) = service(core, saved: credential(core))
        _ = await svc.bootstrap(deviceName: "x")
        _ = try await svc.resume()
        XCTAssertEqual(core.recorded().map(\.path), ["/api/session"])
    }

    func testResumeCoreChangeRejectedAndCredentialDeleted() async throws {
        let core = StubCore()
        core.handle { _ in .json(["authenticated": true, "coreId": "different", "sessionId": "sess"]) }
        let (svc, store) = service(core, saved: credential(core))
        _ = await svc.bootstrap(deviceName: "x")
        do { _ = try await svc.resume(); XCTFail() } catch let e as CoreError { XCTAssertEqual(e.status, 409); XCTAssertEqual(e.message, "Core 身份或登录状态不匹配") }
        XCTAssertNil(try store.load())
    }

    func testResumeDeletesCredentialOn401ButKeepsOnNetworkError() async throws {
        let core = StubCore()
        core.handle { _ in .json(["error": "Unauthorized"], status: 401) }
        let (svc, store) = service(core, saved: credential(core))
        _ = await svc.bootstrap(deviceName: "x")
        do { _ = try await svc.resume(); XCTFail() } catch let e as CoreError { XCTAssertEqual(e.status, 401) }
        XCTAssertNil(try store.load())

        let core2 = StubCore()
        core2.handle { _ in .json(["error": "boom"], status: 500) }
        let (svc2, store2) = service(core2, saved: credential(core2))
        _ = await svc2.bootstrap(deviceName: "x")
        do { _ = try await svc2.resume(); XCTFail() } catch { }
        XCTAssertNotNil(try store2.load())
    }

    func testLogoutBestEffortDeletes() async throws {
        let core = StubCore()
        core.handle { _ in StubResponse(status: 500) }
        let (svc, store) = service(core, saved: credential(core))
        _ = await svc.bootstrap(deviceName: "x")
        await svc.logout()
        XCTAssertEqual(core.recorded("/api/auth/logout").count, 1)
        XCTAssertEqual(core.recorded("/api/auth/logout")[0].headers["Authorization"], "Bearer OLD")
        XCTAssertNil(try store.load())
        let h = await svc.hasSavedLogin
        XCTAssertFalse(h)
    }

    @MainActor func testAppModelFlow() async throws {
        let core = loginCore()
        core.handle { r in
            switch r.path {
            case "/api/client/identity": return .json(self.identityJSON())
            case "/api/auth/start": return .json(["transactionId": "t1", "bindingToken": "b1", "stepId": "s1", "challenge": "password", "expiresAt": 1])
            case "/api/auth/respond": return .json(["token": "TOKEN", "coreId": coreID, "sessionId": "sess", "expiresAt": 1])
            case "/api/state": return .json(stateJSON())
            case "/api/events": return .text("")
            default: return .json(["ok": true])
            }
        }
        let store = InMemoryCredentialStore()
        let model = AppModel(options: LaunchOptions(origin: core.origin.string), store: store, session: core.session, deviceName: "Test Mac", timing: SyncTiming(debounce: 0.01, fallbackInterval: 100, backoff: Backoff(initial: 0.01, maximum: 0.01)))
        await model.start()
        XCTAssertEqual(model.phase, .loggedOut(error: nil)); XCTAssertEqual(model.origin, core.origin.string)
        await model.login(account: "a", password: "p")
        XCTAssertEqual(model.phase, .connected); XCTAssertNotNil(model.workspace)
        await model.logout()
        XCTAssertEqual(model.phase, .loggedOut(error: nil)); XCTAssertNil(model.workspace); XCTAssertNil(try store.load())
    }

    // MARK: Phone, browser, Apple, deletion

    static let allMethods = ["password", "sms", "browser:google", "browser:apple", "apple"]
    static var session: [String: Any] { ["token": "TOKEN", "coreId": coreID, "sessionId": "sess", "expiresAt": 1_760_000_000_000] }

    /// A Core offering every method. `respond` and `poll` answer per call (1-based count of that path).
    func methodsCore(respond: @escaping (Int) -> StubResponse = { _ in .json(AuthTests.session) },
                     poll: @escaping (Int) -> StubResponse = { _ in .json(AuthTests.session) }) -> StubCore {
        let c = StubCore()
        c.handle { [unowned c] r in
            switch r.path {
            case "/api/client/identity": return .json(self.identityJSON(methods: AuthTests.allMethods))
            case "/api/auth/start":
                switch r.json["method"] as? String {
                case "sms": return .json(["transactionId": "t1", "bindingToken": "b1", "stepId": "s1", "challenge": "sms_otp", "expiresAt": 9_999_999_999_999, "resendAfterSeconds": 60])
                case "apple": return .json(["transactionId": "t2", "bindingToken": "b2", "stepId": "s2", "challenge": "apple_id_token", "nonce": "n1", "expiresAt": 9_999_999_999_999])
                case "browser": return .json(["transactionId": "t3", "bindingToken": "b3", "authorizeUrl": "https://user.example.com/nexbot/authorize?state=x", "expiresAt": 9_999_999_999_999, "pollIntervalSeconds": 0.05])
                default: return .json(["error": "unexpected"], status: 400)
                }
            case "/api/auth/respond": return respond(c.recorded("/api/auth/respond").count)
            case "/api/auth/poll": return poll(c.recorded("/api/auth/poll").count)
            case "/api/state": return .json(stateJSON())
            case "/api/events": return .text("")
            default: return .json(["ok": true])
            }
        }
        return c
    }

    @MainActor func appModel(_ core: StubCore, store: InMemoryCredentialStore = InMemoryCredentialStore()) -> AppModel {
        AppModel(options: LaunchOptions(origin: core.origin.string), store: store, session: core.session, deviceName: "Test iPhone",
                 timing: SyncTiming(debounce: 0.01, fallbackInterval: 100, backoff: Backoff(initial: 0.01, maximum: 0.01)))
    }

    func testLoginMethodsFollowThePlatformAppleFlow() {
        for flow in [LoginMethods.AppleFlow.native, .browser] {
            let all = LoginMethods(AuthTests.allMethods, appleFlow: flow)
            XCTAssertTrue(all.password && all.sms && all.google && all.apple)
        }
        // iOS: native `apple` only, never `browser:apple`.
        XCTAssertTrue(LoginMethods(["password", "apple"], appleFlow: .native).apple)
        XCTAssertFalse(LoginMethods(["password", "browser:apple"], appleFlow: .native).apple)
        // macOS: `browser:apple` only (no Sign in with Apple entitlement), never native `apple`.
        XCTAssertTrue(LoginMethods(["password", "browser:apple"], appleFlow: .browser).apple)
        XCTAssertFalse(LoginMethods(["password", "apple"], appleFlow: .browser).apple)
        XCTAssertTrue(LoginMethods(["apple"], appleFlow: .browser).password, "nothing usable keeps the password form")
        #if os(macOS)
        XCTAssertEqual(LoginMethods.AppleFlow.platform, .browser)
        #else
        XCTAssertEqual(LoginMethods.AppleFlow.platform, .native)
        #endif
        XCTAssertEqual(LoginMethods(["one-time-code"]), .passwordOnly, "nothing usable keeps the password form")
        XCTAssertFalse(LoginMethods(["sms"]).password)
    }

    func testAppleThroughTheBrowserNeedsBrowserApple() async throws {
        let core = methodsCore()
        let login = try await service(core).0.startBrowser(origin: core.origin.string, name: "Mac", provider: "apple")
        let start = core.recorded("/api/auth/start")[0].json
        XCTAssertEqual(start["method"] as? String, "browser"); XCTAssertEqual(start["provider"] as? String, "apple"); XCTAssertEqual(start["appReturn"] as? Bool, true)
        XCTAssertEqual(login.pending.transactionId, "t3")
        let nativeOnly = loginCore(identity: identityJSON(methods: ["password", "apple"]))
        do { _ = try await service(nativeOnly).0.startBrowser(origin: nativeOnly.origin.string, name: "Mac", provider: "apple"); XCTFail() }
        catch let e as CoreError { XCTAssertEqual(e.message, "后端未开放该登录方式") }
        XCTAssertEqual(nativeOnly.recorded().map(\.path), ["/api/client/identity"])
    }

    func testSMSLoginSendsCodeThenVerifiesAndRetriesWrongCode() async throws {
        let core = methodsCore(respond: { n in n == 1 ? .json(["error": "验证码错误"], status: 401) : .json(AuthTests.session) })
        let (svc, store) = service(core)
        let login = try await svc.startSMS(origin: core.origin.string, name: "iPhone", phone: "13800138000")
        let start = core.recorded("/api/auth/start")[0].json
        XCTAssertEqual(start["method"] as? String, "sms"); XCTAssertEqual(start["account"] as? String, "13800138000"); XCTAssertEqual(start["name"] as? String, "iPhone")
        XCTAssertEqual(login.resendAfterSeconds, 60); XCTAssertGreaterThan(login.resendWait(), 0)
        do { _ = try await svc.verifySMS(login, code: "000000"); XCTFail() } catch let e as CoreError { XCTAssertEqual(e.message, "验证码错误") }
        guard case .connected(let conn) = try await svc.verifySMS(login, code: "123456") else { return XCTFail("Expected a session") }
        XCTAssertEqual(core.recorded("/api/auth/start").count, 1, "a wrong code is retried on the same transaction")
        let respond = core.recorded("/api/auth/respond")[1].json
        XCTAssertEqual(respond["code"] as? String, "123456"); XCTAssertEqual(respond["transactionId"] as? String, "t1")
        XCTAssertEqual(respond["bindingToken"] as? String, "b1"); XCTAssertEqual(respond["stepId"] as? String, "s1")
        XCTAssertNil(respond["password"]); XCTAssertNil(respond["challenge"])
        XCTAssertEqual(conn.credential.token, "TOKEN"); XCTAssertEqual(try store.load()?.name, "iPhone")
    }

    func testNewMethodsNeedTheCoreToOfferThem() async throws {
        let core = loginCore()
        do { _ = try await service(core).0.startSMS(origin: core.origin.string, name: "n", phone: "13800138000"); XCTFail() }
        catch let e as CoreError { XCTAssertEqual(e.message, "后端未开放该登录方式") }
        do { _ = try await service(core).0.startApple(origin: core.origin.string, name: "n"); XCTFail() }
        catch let e as CoreError { XCTAssertEqual(e.message, "后端未开放该登录方式") }
        XCTAssertEqual(core.recorded().map(\.path), ["/api/client/identity", "/api/client/identity"])
    }

    func testBrowserLoginPollsUntilCoreHandsOverTheSession() async throws {
        let core = methodsCore(poll: { n in n < 2 ? .json(["status": "pending"], status: 202) : .json(AuthTests.session) })
        let (svc, store) = service(core)
        let login = try await svc.startBrowser(origin: core.origin.string, name: "Mac", provider: "google")
        let start = core.recorded("/api/auth/start")[0].json
        XCTAssertEqual(start["method"] as? String, "browser"); XCTAssertEqual(start["provider"] as? String, "google"); XCTAssertEqual(start["appReturn"] as? Bool, true)
        XCTAssertEqual(login.authorizeURL.host, "user.example.com")
        let pending = try await svc.pollBrowser(login)
        XCTAssertNil(pending)
        XCTAssertNil(try store.load())
        guard case .connected(let conn)? = try await svc.pollBrowser(login) else { return XCTFail("Expected a session") }
        XCTAssertEqual(conn.credential.token, "TOKEN"); XCTAssertEqual(try store.load()?.token, "TOKEN")
        let poll = core.recorded("/api/auth/poll")[0].json
        XCTAssertEqual(poll["transactionId"] as? String, "t3"); XCTAssertEqual(poll["bindingToken"] as? String, "b3")
    }

    func testAppleNonceIsLowercaseHexSHA256AndRespondCarriesTheCredential() async throws {
        XCTAssertEqual(AppleNonce.sha256Hex("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        let core = methodsCore()
        let (svc, _) = service(core)
        let login = try await svc.startApple(origin: core.origin.string, name: "iPhone")
        XCTAssertEqual(login.hashedNonce, AppleNonce.sha256Hex("n1"))
        _ = try await svc.finishApple(login, credential: AppleIDCredential(identityToken: "h.p.s", authorizationCode: "code", givenName: "三", familyName: nil))
        let respond = core.recorded("/api/auth/respond")[0].json
        XCTAssertEqual(respond["identityToken"] as? String, "h.p.s"); XCTAssertEqual(respond["authorizationCode"] as? String, "code")
        XCTAssertEqual(respond["givenName"] as? String, "三"); XCTAssertNil(respond["familyName"])
        XCTAssertEqual(respond["transactionId"] as? String, "t2"); XCTAssertEqual(respond["stepId"] as? String, "s2")
        XCTAssertNil(respond["nonce"], "the nonce never goes back to Core")
    }

    @MainActor func testAppModelSMSKeepsTheCodeAfterAWrongAnswer() async throws {
        let core = methodsCore(respond: { n in n == 1 ? .json(["error": "验证码错误"], status: 401) : .json(AuthTests.session) })
        let model = appModel(core)
        await model.start()
        await model.loadLoginMethods()
        XCTAssertTrue(model.loginMethods.sms)
        let sent = await model.sendSMSCode(phone: " 13800138000 ")
        XCTAssertTrue(sent); XCTAssertEqual(model.smsLogin?.phone, "13800138000")
        await model.verifySMSCode("000000")
        XCTAssertEqual(model.phase, .loggedOut(error: "验证码错误")); XCTAssertNotNil(model.smsLogin)
        await model.verifySMSCode("123456")
        XCTAssertEqual(model.phase, .connected); XCTAssertNil(model.smsLogin)
        await model.logout()
    }

    @MainActor func testAppModelBrowserLoginOpensThenPolls() async throws {
        let core = methodsCore(poll: { n in n < 2 ? .json(["status": "pending"], status: 202) : .json(AuthTests.session) })
        let model = appModel(core)
        await model.start()
        var opened: URL?
        await model.loginWithBrowser(provider: "google") { url in opened = url; return true }
        XCTAssertEqual(opened?.host, "user.example.com")
        XCTAssertEqual(model.phase, .connected); XCTAssertFalse(model.isWaitingForBrowser); XCTAssertFalse(model.isLoggingIn)
        XCTAssertEqual(core.recorded("/api/auth/poll").count, 2)
        await model.logout()
    }

    @MainActor func testAppModelBrowserLoginStopsOnCoreRefusalAndWhenNoBrowser() async throws {
        let core = methodsCore(poll: { _ in .json(["error": "登录未完成，请重试"], status: 401) })
        let model = appModel(core)
        await model.start()
        await model.loginWithBrowser(provider: "google") { _ in true }
        XCTAssertEqual(model.phase, .loggedOut(error: "登录未完成，请重试"))
        await model.loginWithBrowser(provider: "google") { _ in false }
        XCTAssertEqual(model.phase, .loggedOut(error: "无法打开浏览器，请重试"))
        XCTAssertEqual(core.recorded("/api/auth/poll").count, 1)
    }

    @MainActor func testAppModelBrowserLoginBacksOffOnTransient429AndEnforcesHTTPSPrivacyURL() async throws {
        let core = methodsCore(poll: { n in
            n == 1 ? .json(["error": "请求太频繁，请稍后再试"], status: 429) : .json(AuthTests.session)
        })
        let model = appModel(core)
        await model.start()
        await model.loginWithBrowser(provider: "google") { _ in true }
        XCTAssertEqual(model.phase, .connected)
        XCTAssertEqual(core.recorded("/api/auth/poll").count, 2)
        await model.logout()

        XCTAssertEqual(CoreOrigin.privacyPolicyURL(for: "https://self.example.com").absoluteString, "https://self.example.com/privacy.html")
        XCTAssertEqual(CoreOrigin.privacyPolicyURL(for: "http://127.0.0.1:8799"), CoreOrigin.defaultPrivacyPolicyURL)
        XCTAssertEqual(CoreOrigin.privacyPolicyURL(for: ""), CoreOrigin.defaultPrivacyPolicyURL)
    }

    @MainActor func testAppModelAppleLoginAndCancel() async throws {
        let core = methodsCore()
        let model = appModel(core)
        await model.start()
        await model.loginWithApple { _ in throw CoreError.cancelled }
        XCTAssertEqual(model.phase, .loggedOut(error: nil)); XCTAssertTrue(core.recorded("/api/auth/respond").isEmpty)
        var nonce: String?
        await model.loginWithApple { hashed in
            nonce = hashed
            return AppleIDCredential(identityToken: "h.p.s", authorizationCode: "code")
        }
        XCTAssertEqual(nonce, AppleNonce.sha256Hex("n1")); XCTAssertEqual(model.phase, .connected)
        await model.logout()
    }

    private static func choice(_ provider: String) -> StubResponse {
        .json(["status": "choose_account", "provider": provider, "transactionId": "new-t", "bindingToken": "new-b",
               "stepId": "new-s", "expiresAt": 9_999_999_999_999])
    }

    @MainActor func testVerifiedPhoneRetriesOriginalAccountWithoutAnotherSMS() async throws {
        let core = methodsCore(respond: { call in
            if call == 1 { return AuthTests.choice("phone") }
            if call == 2 { return .json(["error": "密码错误"], status: 400) }
            return .json(AuthTests.session)
        })
        let store = InMemoryCredentialStore()
        let model = appModel(core, store: store)
        await model.start()
        await model.sendSMSCode(phone: "13800138000")
        await model.verifySMSCode("123456")
        let choice = try XCTUnwrap(model.accountChoice)
        XCTAssertEqual(choice.provider, .phone); XCTAssertNil(model.smsLogin); XCTAssertNil(model.workspace)
        do { try await model.completeAccountChoice(.link(email: "old@example.com", password: "wrong")); XCTFail() }
        catch let error as CoreError { XCTAssertEqual(error.status, 400) }
        XCTAssertEqual(model.accountChoice, choice); XCTAssertNil(try store.load())
        try await model.completeAccountChoice(.link(email: " old@example.com ", password: " secret "))
        XCTAssertEqual(core.recorded("/api/auth/start").count, 1)
        let answers = core.recorded("/api/auth/respond").dropFirst()
        XCTAssertEqual(answers.count, 2)
        for answer in answers {
            XCTAssertEqual(answer.json["choice"] as? String, "link"); XCTAssertEqual(answer.json["email"] as? String, "old@example.com")
            XCTAssertEqual(answer.json["transactionId"] as? String, "new-t"); XCTAssertEqual(answer.json["bindingToken"] as? String, "new-b")
            XCTAssertEqual(answer.json["stepId"] as? String, "new-s"); XCTAssertNil(answer.json["code"])
        }
        XCTAssertEqual(answers.last?.json["password"] as? String, " secret ")
        XCTAssertEqual(try store.load()?.name, "Test iPhone"); XCTAssertNil(model.accountChoice); XCTAssertEqual(model.phase, .connected)
        await model.logout()
    }

    @MainActor func testAccountChoiceExitsWithCoreMessageOn409410And401() async throws {
        for (status, serverMessage) in [
            (409, "此邮箱已被其他账号使用"),
            (410, "验证已失效，请重新登录"),
            (401, "登录事务无效或已过期，请重新登录"),
        ] {
            let core = methodsCore(respond: { call in
                call == 1 ? AuthTests.choice("phone") : .json(["error": serverMessage], status: status)
            })
            let store = InMemoryCredentialStore()
            let model = appModel(core, store: store)
            await model.start()
            await model.sendSMSCode(phone: "13800138000")
            await model.verifySMSCode("123456")
            XCTAssertNotNil(model.accountChoice)
            try await model.completeAccountChoice(.link(email: "old@example.com", password: "secret"))
            XCTAssertNil(model.accountChoice)
            XCTAssertEqual(model.phase, .loggedOut(error: serverMessage))
            XCTAssertNil(try store.load())
        }
    }

    @MainActor func testBrowserChoiceCanCancelAndNativeAppleCanRegister() async throws {
        let core = methodsCore(respond: { $0 == 1 ? AuthTests.choice("apple") : .json(AuthTests.session) },
                               poll: { _ in AuthTests.choice("google") })
        let store = InMemoryCredentialStore()
        let model = appModel(core, store: store)
        await model.start()
        await model.loginWithBrowser(provider: "google") { _ in true }
        XCTAssertEqual(model.accountChoice?.provider, .google); XCTAssertFalse(model.isWaitingForBrowser)
        model.cancelAccountChoice()
        XCTAssertNil(model.accountChoice); XCTAssertEqual(model.phase, .loggedOut(error: nil))
        XCTAssertTrue(core.recorded("/api/auth/respond").isEmpty)
        await model.loginWithApple { _ in AppleIDCredential(identityToken: "id", authorizationCode: nil) }
        XCTAssertEqual(model.accountChoice?.provider, .apple); XCTAssertNil(try store.load())
        try await model.completeAccountChoice(.register)
        let request = try XCTUnwrap(core.recorded("/api/auth/respond").last)
        XCTAssertEqual(request.json as? [String: String], ["transactionId": "new-t", "bindingToken": "new-b", "stepId": "new-s", "choice": "register"])
        XCTAssertEqual(model.phase, .connected)
        await model.logout()
    }

    func testAuthenticatedAccountLinkRequestsAndOldCoreFallback() async throws {
        let core = StubCore(), client = core.client()
        core.handle { [unowned core] request in
            switch request.path {
            case "/api/account/methods":
                return .json(["email": "old@example.com", "phone": "", "google": false, "apple": false, "canBind": true,
                              "available": ["phone", "apple", "future"]])
            case "/api/account/link/start":
                if request.json["provider"] as? String == "phone" { return .json(["ticket": "sms", "expiresAt": 9_999_999_999_999]) }
                return .json(["ticket": "browser", "expiresAt": 9_999_999_999_999, "authorizeUrl": "https://example.com/authorize"])
            case "/api/account/link/poll":
                if core.recorded(request.path).count == 1 { return .json(["status": "pending"]) }
                return .json(["status": "ready", "label": "Apple ID"])
            case "/api/account/link/confirm": return .json(["status": "linked"])
            default: return .json([:], status: 404)
            }
        }
        let methods = try await client.accountMethods()
        XCTAssertEqual(methods?.providers, [.phone, .apple]); XCTAssertTrue(core.recorded()[0].json.isEmpty)
        let sms = try await client.startAccountLink(.phone, password: "secret", phone: "13800138000")
        try await client.confirmAccountLink(sms, code: "123456")
        let browser = try await client.startAccountLink(.apple, password: "secret")
        let pending = try await client.pollAccountLink(browser)
        let label = try await client.pollAccountLink(browser)
        XCTAssertNil(pending); XCTAssertEqual(label, "Apple ID")
        XCTAssertEqual(core.recorded("/api/account/link/confirm").count, 1)
        try await client.confirmAccountLink(browser)
        let starts = core.recorded("/api/account/link/start"), confirms = core.recorded("/api/account/link/confirm")
        XCTAssertEqual(starts[0].json["phone"] as? String, "13800138000"); XCTAssertNil(starts[0].json["appReturn"])
        XCTAssertEqual(starts[1].json["appReturn"] as? Bool, true); XCTAssertNil(starts[1].json["phone"])
        XCTAssertEqual(confirms[0].json as? [String: String], ["ticket": "sms", "code": "123456"])
        XCTAssertEqual(confirms[1].json as? [String: String], ["ticket": "browser"])
        for request in core.recorded() {
            XCTAssertEqual(request.headers["Authorization"], "Bearer tok"); XCTAssertEqual(request.method, "POST")
            if !request.path.hasSuffix("/start") { XCTAssertNil(request.json["password"]) }
        }
        core.handle { _ in .json([:], status: 404) }
        let unsupported = try await client.accountMethods()
        XCTAssertNil(unsupported)

        core.handle { _ in
            .json(["email": "", "phone": "138****8000", "google": true, "apple": false, "canBind": false, "available": ["apple"]])
        }
        let readOnly = try await client.accountMethods()
        XCTAssertEqual(readOnly?.providers, [.phone, .google])
    }

    @MainActor func testDeleteAccountClearsTheLoginOrShowsCoreRefusal() async throws {
        var refuse = true
        let core = loginCore()
        core.handle { r in
            switch r.path {
            case "/api/client/identity": return .json(self.identityJSON())
            case "/api/auth/start": return .json(["transactionId": "t1", "bindingToken": "b1", "stepId": "s1", "challenge": "password", "expiresAt": 1])
            case "/api/auth/respond": return .json(AuthTests.session)
            case "/api/account/delete":
                return refuse ? .json(["error": "这是这台 NexBot 的主账号，不能在这里注销"], status: 403) : .json(["status": "deleting"], status: 202)
            case "/api/state": return .json(stateJSON())
            case "/api/events": return .text("")
            default: return .json(["ok": true])
            }
        }
        let store = InMemoryCredentialStore()
        let model = appModel(core, store: store)
        await model.start()
        await model.login(account: "a", password: "p")
        XCTAssertEqual(model.phase, .connected)
        do { try await model.deleteAccount(); XCTFail() } catch let e as CoreError { XCTAssertEqual(e.status, 403); XCTAssertEqual(e.message, "这是这台 NexBot 的主账号，不能在这里注销") }
        XCTAssertEqual(model.phase, .connected); XCTAssertNotNil(try store.load())
        refuse = false
        try await model.deleteAccount()
        let delete = try XCTUnwrap(core.recorded("/api/account/delete").last)
        XCTAssertEqual(delete.json["confirm"] as? String, "DELETE"); XCTAssertEqual(delete.headers["Authorization"], "Bearer TOKEN")
        XCTAssertEqual(model.phase, .loggedOut(error: nil)); XCTAssertNil(model.workspace); XCTAssertNil(try store.load()); XCTAssertFalse(model.hasSavedLogin)
        XCTAssertTrue(core.recorded("/api/auth/logout").isEmpty, "the sessions are already revoked by Core")
    }
}
