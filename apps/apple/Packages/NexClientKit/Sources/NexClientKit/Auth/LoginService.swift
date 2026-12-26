import Foundation

/// An authenticated link to a Core.
public struct Connection: Sendable {
    public let credential: StoredCredential
    public let client: CoreClient
    public let needsNickname: Bool?
    public let suggestedNickname: String?
    public var origin: CoreOrigin { client.origin }

    public init(credential: StoredCredential, client: CoreClient, needsNickname: Bool? = nil, suggestedNickname: String? = nil) {
        self.credential = credential
        self.client = client
        self.needsNickname = needsNickname
        self.suggestedNickname = suggestedNickname
    }
}

/// What the login form needs before the user types anything.
public struct ConnectionDefaults: Sendable, Equatable {
    public var origin: String
    public var name: String
    /// A saved login exists and can be resumed.
    public var hasSavedLogin: Bool
    /// True when silent Keychain startup hit `-25308` (locked) and must retry on screen unlock (S2.20).
    public var keychainLocked: Bool

    public init(origin: String, name: String, hasSavedLogin: Bool, keychainLocked: Bool = false) {
        self.origin = origin
        self.name = name
        self.hasSavedLogin = hasSavedLogin
        self.keychainLocked = keychainLocked
    }
}

/// Discover, login, resume and logout, with the same rules as the Electron shell.
public actor LoginService {
    private let store: CredentialStore
    private let session: URLSession
    private let defaultOrigin: CoreOrigin
    private let overrideOrigin: CoreOrigin?
    private var saved: StoredCredential?
    private var deferredWriteback: (credential: StoredCredential, serial: Int)?
    private var mutationSerial = 0
    private var repointed = false
    private var loaded = false

    public init(store: CredentialStore, session: URLSession = CoreClient.makeSession(), defaultOrigin: CoreOrigin = .default, overrideOrigin: CoreOrigin? = nil) {
        self.store = store; self.session = session; self.defaultOrigin = defaultOrigin; self.overrideOrigin = overrideOrigin
    }

    /// Loads the saved login and applies an explicit origin override (which forces identity verification on resume).
    /// When `silent == true` (macOS desktop cold start), uses `store.loadSilent()` so locked Keychain (`-25308`)
    /// never prompts and instead signals `keychainLocked = true` for unlock retry (S2.20).
    public func bootstrap(deviceName: String, silent: Bool = false) -> ConnectionDefaults {
        var keychainLocked = false
        if !loaded {
            if silent {
                switch store.loadSilent() {
                case .found(let disk):
                    loaded = true
                    if let existing = saved {
                        saved = existing.version >= disk.version ? existing : disk
                    } else {
                        saved = disk
                    }
                case .temporarilyUnavailable:
                    keychainLocked = true
                case .notFound, .aclMismatch, .corrupt:
                    loaded = true
                }
            } else {
                loaded = true
                let disk = try? store.load()
                if let existing = saved, let disk {
                    saved = existing.version >= disk.version ? existing : disk
                } else if saved == nil {
                    saved = disk
                }
            }
        }
        if var s = saved, let o = overrideOrigin, s.origin != o.string {
            s.origin = o.string; saved = s; repointed = true
            try? store.save(s)
        }
        return ConnectionDefaults(
            origin: saved?.origin ?? overrideOrigin?.string ?? defaultOrigin.string,
            name: saved?.name.nonEmpty ?? deviceName,
            hasSavedLogin: saved != nil,
            keychainLocked: keychainLocked
        )
    }

    public var hasSavedLogin: Bool { saved != nil }
    public var currentSavedCredential: StoredCredential? { saved }

    private func client(_ origin: CoreOrigin, token: String? = nil) -> CoreClient { CoreClient(origin: origin, token: token, session: session) }

    private func resolve(_ originText: String) throws -> CoreOrigin { try CoreOrigin(originText.isEmpty ? defaultOrigin.string : originText) }

    /// Fetches the identity and checks everything a login with `method` (a `loginMethods` value) needs, in Electron's order.
    public func discover(origin: CoreOrigin, method: String = "password") async throws -> ClientIdentity {
        let identity = try await client(origin).identity()
        try Task.checkCancellation()
        guard identity.version == 1, !identity.coreId.isEmpty else { throw CoreError(kind: .unsupported, message: "Core 不支持客户端协议 v1") }
        guard origin.allowsPasswordLogin else { throw CoreError(kind: .unsupported, message: "账号登录需要 HTTPS 后端地址，请为服务配置 HTTPS 连接") }
        guard identity.loginRequired else { throw CoreError(kind: .unsupported, message: "后端须启用 NexorAI 账号登录") }
        guard identity.loginMethods.contains(method) else {
            throw CoreError(kind: .unsupported, message: method == "password" ? "后端须启用 NexorAI 账号登录" : "后端未开放该登录方式")
        }
        guard identity.initialized else { throw CoreError(kind: .unsupported, message: "后端尚未关联账号，请先在服务器运行 init 完成初始化") }
        return identity
    }

    /// The sign-in methods the Core at `originText` offers (for the login form; nothing is checked beyond the answer).
    public func loginMethods(origin originText: String) async throws -> LoginMethods {
        do {
            let identity = try await client(resolve(originText)).identity()
            return LoginMethods(identity.loginMethods)
        } catch { throw CoreError.wrap(error) }
    }

    /// Password login; saves the credential on success.
    public func login(origin originText: String, name: String, account: String, password: String) async throws -> Connection {
        do {
            let origin = try resolve(originText)
            let identity = try await discover(origin: origin)
            let http = client(origin)
            let clientInstanceId = try? store.clientInstanceId()
            let transaction: LoginTransaction = try await http.post("/api/auth/start", body: StartBody(account: account, name: name, clientInstanceId: clientInstanceId))
            let granted: LoginSession = try await http.post("/api/auth/respond", body: RespondBody(transaction: transaction, password: password))
            return try await finish(granted, origin: origin, coreId: identity.coreId, name: name)
        } catch { throw CoreError.wrap(error) }
    }

    /// Unified email entry: decides whether `email` proceeds to password login (Step 2a)
    /// or account creation (Step 2b, where Core has already dispatched the verification code).
    public func continueEmail(origin originText: String, email rawEmail: String) async throws -> EmailContinueOutcome {
        do {
            let origin = try resolve(originText)
            _ = try await discover(origin: origin, method: "password")
            let normalizedInput = rawEmail.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            try Task.checkCancellation()
            let reply: EmailContinueReply = try await client(origin).post("/api/auth/email/continue", body: EmailContinueBody(email: normalizedInput))
            try Task.checkCancellation()
            let normalized = reply.email?.trimmingCharacters(in: .whitespacesAndNewlines).nonEmpty ?? normalizedInput
            switch reply.status {
            case "login":
                return .login(email: normalized)
            case "register":
                let resend = reply.resendAfterSeconds.flatMap { $0 >= 0 ? $0 : nil } ?? 60
                return .register(email: normalized, resendAfterSeconds: resend)
            default:
                throw CoreError(kind: .decoding, message: "服务返回的数据无法识别，请稍后重试")
            }
        } catch { throw CoreError.wrap(error) }
    }

    /// Resends the 6-digit registration code via `POST /api/auth/register/code`.
    func sendRegistrationCode(origin originText: String, email: String) async throws -> Double {
        let origin = try resolve(originText)
        guard origin.allowsPasswordLogin else { throw CoreError.invalidOrigin("账号注册需要 HTTPS 或私有网络地址") }
        try Task.checkCancellation()
        let (status, data) = try await client(origin).postForStatus("/api/auth/register/code", body: RegisterCodeBody(email: email))
        guard status == 202,
              let reply = try? JSONDecoder().decode(RegisterCodeReply.self, from: data),
              reply.status == "accepted"
        else { throw CoreError(kind: .decoding, message: "验证码发送失败，请重试") }
        return reply.resendAfterSeconds.flatMap { $0 >= 0 ? $0 : nil } ?? 60
    }

    /// Creates a new email account with `autoLogin: true`. Returns `.connected` when Core issues a session,
    /// or `.autoLoginFailed` if the account was created but auto-login degraded to password entry.
    func registerAccount(
        origin originText: String,
        name: String,
        email: String,
        code: String,
        password: String,
        passwordConfirm: String
    ) async throws -> RegistrationOutcome {
        do {
            let origin = try resolve(originText)
            let identity = try await discover(origin: origin, method: "password")
            let body = RegisterAccountBody(
                email: email,
                code: code,
                password: password,
                passwordConfirm: passwordConfirm,
                autoLogin: true,
                name: name,
                clientInstanceId: try? store.clientInstanceId()
            )
            try Task.checkCancellation()
            let (status, data) = try await client(origin).postForStatus("/api/auth/register", body: body)
            guard status == 201,
                  let reply = try? JSONDecoder().decode(RegistrationReply.self, from: data),
                  reply.status == "registered"
            else { throw CoreError(kind: .decoding, message: "注册未完成，请重试") }
            if reply.autoLoginFailed == true {
                return .autoLoginFailed(email: email)
            }
            guard let token = reply.token, !token.isEmpty else {
                return .autoLoginFailed(email: email)
            }
            let session = LoginSession(
                token: token,
                coreId: reply.coreId ?? "",
                sessionId: reply.sessionId ?? "",
                expiresAt: reply.expiresAt ?? 0,
                needsNickname: reply.needsNickname ?? true,
                suggestedNickname: reply.suggestedNickname
            )
            let connection = try await finish(session, origin: origin, coreId: identity.coreId, name: name)
            return .connected(connection)
        } catch { throw CoreError.wrap(error) }
    }

    /// Phone login, step 1: Core texts a code to `phone`.
    public func startSMS(origin originText: String, name: String, phone: String) async throws -> SMSLogin {
        do {
            let origin = try resolve(originText)
            let identity = try await discover(origin: origin, method: "sms")
            let body = MethodStartBody(method: "sms", account: phone, name: name, clientInstanceId: try? store.clientInstanceId())
            let step: LoginStep = try await client(origin).post("/api/auth/start", body: body)
            try Task.checkCancellation()
            guard step.challenge == "sms_otp" else { throw CoreError(kind: .unsupported, message: "后端未开放该登录方式") }
            return SMSLogin(pending: pending(step, origin: origin, coreId: identity.coreId, name: name), phone: phone, sentAt: Date(),
                            resendAfterSeconds: step.resendAfterSeconds.flatMap { $0 > 0 ? $0 : nil } ?? 60)
        } catch { throw CoreError.wrap(error) }
    }

    /// Phone login, step 2. A wrong code (401) may be corrected and sent again on the same ``SMSLogin``.
    public func verifySMS(_ login: SMSLogin, code: String) async throws -> LoginOutcome {
        do {
            let p = login.pending
            let response: VerifiedLogin = try await client(p.origin).post("/api/auth/respond", body: SMSRespondBody(p, code: code))
            return try await verified(response, for: p, phone: login.phone)
        } catch { throw CoreError.wrap(error) }
    }

    /// Browser sign-in (`provider` is `google`, or `apple` on macOS): opens a transaction whose page sends the user back to `nexbot://auth/complete`.
    public func startBrowser(origin originText: String, name: String, provider: String) async throws -> BrowserLogin {
        do {
            let origin = try resolve(originText)
            let identity = try await discover(origin: origin, method: "browser:" + provider)
            let body = MethodStartBody(method: "browser", provider: provider, name: name, clientInstanceId: try? store.clientInstanceId(), appReturn: true)
            let start: BrowserStart = try await client(origin).post("/api/auth/start", body: body)
            try Task.checkCancellation()
            guard let url = URL(string: start.authorizeUrl), let scheme = url.scheme?.lowercased(), scheme == "https" || scheme == "http"
            else { throw CoreError(kind: .unsupported, message: "登录地址无效，请重试") }
            let p = PendingLogin(origin: origin, coreId: identity.coreId, name: name, transactionId: start.transactionId, bindingToken: start.bindingToken, stepId: "", expiresAt: start.expiresAt)
            return BrowserLogin(pending: p, authorizeURL: url, pollInterval: start.pollIntervalSeconds)
        } catch { throw CoreError.wrap(error) }
    }

    /// Nil while Core waits for the browser (202). A 200 completes polling, even when account selection follows.
    public func pollBrowser(_ login: BrowserLogin) async throws -> LoginOutcome? {
        do {
            let p = login.pending
            let (status, data) = try await client(p.origin).postForStatus("/api/auth/poll", body: PollBody(transactionId: p.transactionId, bindingToken: p.bindingToken))
            if status == 202 { return nil }
            return try await verified(JSONDecoder().decode(VerifiedLogin.self, from: data), for: p)
        } catch { throw CoreError.wrap(error) }
    }

    /// Native Sign in with Apple, step 1: Core's nonce for the Apple ID request.
    public func startApple(origin originText: String, name: String) async throws -> AppleLogin {
        do {
            let origin = try resolve(originText)
            let identity = try await discover(origin: origin, method: "apple")
            let body = MethodStartBody(method: "apple", name: name, clientInstanceId: try? store.clientInstanceId())
            let step: LoginStep = try await client(origin).post("/api/auth/start", body: body)
            try Task.checkCancellation()
            guard step.challenge == "apple_id_token", let nonce = step.nonce, !nonce.isEmpty else { throw CoreError(kind: .unsupported, message: "后端未开放该登录方式") }
            return AppleLogin(pending: pending(step, origin: origin, coreId: identity.coreId, name: name), nonce: nonce)
        } catch { throw CoreError.wrap(error) }
    }

    /// Native Sign in with Apple, step 2. One submit per ``AppleLogin``: after a failure, start again.
    public func finishApple(_ login: AppleLogin, credential: AppleIDCredential) async throws -> LoginOutcome {
        do {
            let p = login.pending
            let response: VerifiedLogin = try await client(p.origin).post("/api/auth/respond", body: AppleRespondBody(p, credential: credential))
            return try await verified(response, for: p)
        } catch { throw CoreError.wrap(error) }
    }

    private func verified(_ response: VerifiedLogin, for p: PendingLogin, phone: String? = nil) async throws -> LoginOutcome {
        try Task.checkCancellation()
        switch response {
        case .session(let session):
            return .connected(try await finish(session, origin: p.origin, coreId: p.coreId, name: p.name))
        case .choice(let provider, let step, let display):
            // Core may rotate all three transaction fields. Keep the original Core and device identity.
            let next = PendingLogin(origin: p.origin, coreId: p.coreId, name: p.name, transactionId: step.transactionId,
                                    bindingToken: step.bindingToken, stepId: step.stepId, expiresAt: step.expiresAt)
            return .chooseAccount(AccountChoice(provider: provider, pending: next, phone: phone, display: display))
        }
    }

    public func completeChoice(_ choice: AccountChoice, decision: AccountDecision) async throws -> Connection {
        do {
            let p = choice.pending
            let granted: LoginSession = try await client(p.origin).post("/api/auth/respond", body: AccountDecisionBody(p, decision: decision))
            return try await finish(granted, origin: p.origin, coreId: p.coreId, name: p.name)
        } catch { throw CoreError.wrap(error) }
    }

    private func pending(_ step: LoginStep, origin: CoreOrigin, coreId: String, name: String) -> PendingLogin {
        PendingLogin(origin: origin, coreId: coreId, name: name, transactionId: step.transactionId, bindingToken: step.bindingToken, stepId: step.stepId, expiresAt: step.expiresAt)
    }

    /// Saves the session Core issued at the end of any login method.
    private func finish(_ granted: LoginSession, origin: CoreOrigin, coreId: String, name: String) async throws -> Connection {
        try Task.checkCancellation()
        guard granted.coreId == coreId else { throw CoreError.identityChanged("Core 身份在登录期间发生变化") }
        let credential = StoredCredential(
            origin: origin.string,
            name: name,
            token: granted.token,
            coreId: granted.coreId,
            sessionId: granted.sessionId,
            expiresAt: granted.expiresAt,
            needsNickname: granted.needsNickname,
            suggestedNickname: granted.needsNickname == true ? granted.suggestedNickname : nil
        )
        do { try store.save(credential) } catch {
            // Never leave an issued session behind that this device can no longer revoke.
            try? await client(origin, token: granted.token).post("/api/auth/logout", body: EmptyBody())
            throw error
        }
        // Manual login cancels any stale deferred Keychain writeback and advances mutationSerial (S2.20 / S2.21).
        deferredWriteback = nil
        mutationSerial += 1
        saved = credential
        loaded = true
        return Connection(
            credential: credential,
            client: client(origin, token: granted.token),
            needsNickname: granted.needsNickname,
            suggestedNickname: granted.suggestedNickname
        )
    }

    /// Resumes the saved login. 401/403/409 delete the credential ONLY if no newer authoritative session or
    /// manual login superseded this resume attempt while `/api/session` was in flight (S2.21).
    public func resume() async throws -> Connection {
        let old = saved
        let startSerial = mutationSerial
        do {
            let origin = try CoreOrigin(old?.origin ?? defaultOrigin.string)
            if repointed || !origin.isHTTPS {
                let identity = try await client(origin).identity()
                try Task.checkCancellation()
                guard mutationSerial == startSerial else { throw CancellationError() }
                guard identity.version == 1, !identity.coreId.isEmpty else { throw CoreError(kind: .unsupported, message: "Core 不支持客户端协议 v1") }
                guard let old, old.coreId == identity.coreId, identity.loginRequired else { throw CoreError.identityChanged("Core 身份已变化，请重新登录") }
            }
            guard let old else { throw CoreError.identityChanged("Core 身份已变化，请重新登录") }
            let check: SessionCheck = try await client(origin).post("/api/session", body: SessionBody(token: old.token))
            try Task.checkCancellation()
            // Discard late resume response if an authoritative Daemon snapshot or manual login superseded it (S2.21)!
            guard mutationSerial == startSerial else { throw CancellationError() }
            guard check.authenticated, check.coreId == old.coreId else { throw CoreError.identityChanged("Core 身份或登录状态不匹配") }
            var credential = old
            if let e = check.expiresAt { credential.expiresAt = e }
            return Connection(
                credential: credential,
                client: client(origin, token: old.token),
                needsNickname: credential.needsNickname,
                suggestedNickname: credential.suggestedNickname
            )
        } catch {
            let wrapped = CoreError.wrap(error)
            if wrapped.isCancellation { throw wrapped }
            // Never forget a newer authoritative session or manual login due to a late 401 from an older attempt (S2.21)!
            if wrapped.invalidatesCredential && mutationSerial == startSerial {
                if let current = saved, let old, (!current.sameIdentity(as: old) || current.version > old.version) {
                    throw CancellationError()
                }
                forget()
            }
            throw wrapped
        }
    }

    /// The saved login as a ready connection, without a request. Core checks the token on every call, so the first sync
    /// proves it just as ``resume()`` would. Nil when only ``resume()`` is safe or useful: a repointed or plain-HTTP origin
    /// must show its identity before it sees the token, and an expired record needs Core's current expiry.
    public func savedConnection(now: Date = Date()) -> Connection? {
        guard !repointed, let saved, !saved.token.isEmpty, !saved.coreId.isEmpty,
              saved.expiresAt > now.timeIntervalSince1970 * 1000,
              let origin = try? CoreOrigin(saved.origin), origin.isHTTPS else { return nil }
        return Connection(
            credential: saved,
            client: client(origin, token: saved.token),
            needsNickname: saved.needsNickname,
            suggestedNickname: saved.suggestedNickname
        )
    }

    /// Persists the session-scoped nickname onboarding state on the saved credential when its identity still matches.
    public func persistOnboardingState(
        for expected: StoredCredential,
        needsNickname: Bool,
        suggestedNickname: String?
    ) {
        guard var current = saved, current.sameIdentity(as: expected) else { return }
        var normalizedSuggested: String?
        if needsNickname {
            normalizedSuggested = suggestedNickname ?? current.suggestedNickname
            if normalizedSuggested == nil,
               case .found(let disk) = store.loadSilent(),
               disk.sameIdentity(as: current),
               disk.needsNickname == true {
                normalizedSuggested = disk.suggestedNickname
            }
        } else {
            normalizedSuggested = nil
        }
        guard current.needsNickname != needsNickname || current.suggestedNickname != normalizedSuggested else { return }
        current.needsNickname = needsNickname
        current.suggestedNickname = normalizedSuggested
        saved = current
        do {
            _ = try store.saveIfGenerationMatches(current, expectedGeneration: current.loginGeneration ?? 0)
            // Any earlier queued writeback for this session is now superseded by the freshly persisted state.
            deferredWriteback = nil
        } catch let err as KeychainError where err.status == errSecInteractionNotAllowed {
            deferredWriteback = (credential: current, serial: mutationSerial)
        } catch {
            // Keep in-memory state even if Keychain write fails transiently.
        }
    }

    /// Stores a refreshed session (`/api/auth/refresh`) in place of the saved one: new token, session id and expiry,
    /// same origin, device name and Core id. Returns the updated record even when the keychain write fails (the error
    /// is thrown afterwards), because the old token is already dead on Core.
    @discardableResult
    public func persistRefreshed(_ granted: LoginSession) throws -> StoredCredential {
        guard var credential = saved, credential.coreId == granted.coreId else { throw CoreError.identityChanged("Core 身份已变化，请重新登录") }
        credential.token = granted.token
        if !granted.sessionId.isEmpty { credential.sessionId = granted.sessionId }
        credential.expiresAt = granted.expiresAt
        mutationSerial += 1
        saved = credential
        try store.save(credential)
        return credential
    }

    /// Applies an authoritative session pushed by the background Daemon (R05 / P1-03 / S2.20 / S2.21).
    /// Monotonic by `(loginGeneration, tokenVersion)`. If Keychain is temporarily locked (`-25308`),
    /// queues an identity- and serial-bound deferred writeback rather than dropping the login or prompting.
    @discardableResult
    public func applyAuthoritativeSession(_ updated: StoredCredential) -> Bool {
        if let current = saved, current.version > updated.version {
            return false
        }
        // On cold start before `bootstrap`, silently read the same-identity disk record so missing nickname fields
        // from Daemon IPC snapshots never overwrite persisted `needsNickname` / `suggestedNickname`.
        let baseline: StoredCredential?
        if let current = saved {
            baseline = current
        } else if !loaded, case .found(let disk) = store.loadSilent() {
            baseline = disk
        } else {
            baseline = nil
        }
        var merged = updated
        if let baseline, baseline.sameIdentity(as: updated) {
            if merged.needsNickname == nil {
                merged.needsNickname = baseline.needsNickname
            }
            if merged.suggestedNickname == nil, merged.needsNickname == true {
                merged.suggestedNickname = baseline.suggestedNickname
            }
        }
        mutationSerial += 1
        let mySerial = mutationSerial
        saved = merged
        loaded = true
        do {
            let written = try store.saveIfGenerationMatches(merged, expectedGeneration: merged.loginGeneration ?? 0)
            if written { deferredWriteback = nil }
            return true
        } catch let err as KeychainError where err.status == errSecInteractionNotAllowed {
            deferredWriteback = (credential: merged, serial: mySerial)
            return true
        } catch {
            // Keep newer in-memory session even if Keychain write fails transiently.
            return true
        }
    }

    /// Flushes a deferred Keychain writeback after screen unlock ONLY if identity, serial, generation and version still match (S2.20).
    /// When memory is still missing onboarding flags (e.g. cold-start Daemon push while Keychain was locked),
    /// silently reads the same-identity disk record first to backfill missing `needsNickname` / `suggestedNickname`
    /// while preserving the newer token and version.
    @discardableResult
    public func flushDeferredWriteback() -> Bool {
        guard let pending = deferredWriteback else { return false }
        guard pending.serial == mutationSerial,
              var current = saved,
              current.sameIdentity(as: pending.credential),
              current.version == pending.credential.version
        else {
            deferredWriteback = nil
            return false
        }
        let needsOnboardingBackfill = (current.needsNickname == nil)
            || (current.needsNickname == true && current.suggestedNickname == nil)
        if needsOnboardingBackfill,
           case .found(let disk) = store.loadSilent(),
           disk.sameIdentity(as: current) {
            if current.needsNickname == nil {
                current.needsNickname = disk.needsNickname
            }
            if current.needsNickname == true && current.suggestedNickname == nil {
                current.suggestedNickname = disk.suggestedNickname
            }
            saved = current
        }
        do {
            // Write `current` (the latest verified in-memory record) rather than `pending.credential` so
            // any newer onboarding flags cannot be rolled back by an older queued snapshot.
            let written = try store.saveIfGenerationMatches(
                current,
                expectedGeneration: current.loginGeneration ?? 0
            )
            if written { deferredWriteback = nil }
            return written
        } catch {
            return false
        }
    }

    /// Best-effort server logout for `expected` (or the current saved credential), then deletes the local credential
    /// ONLY if no newer or different session superseded it while `/api/auth/logout` was in flight.
    public func logout(expected: StoredCredential? = nil) async {
        let target = expected ?? saved
        let startSerial = mutationSerial
        if let s = target, let origin = try? CoreOrigin(s.origin) {
            try? await client(origin, token: s.token).post("/api/auth/logout", body: EmptyBody())
        }
        if let target, let current = saved {
            if !current.sameIdentity(as: target) || current.version > target.version {
                return
            }
        } else if mutationSerial != startSerial && saved != nil {
            return
        }
        forget()
    }

    /// Deletes the saved credential without contacting Core.
    public func forget() {
        mutationSerial += 1
        deferredWriteback = nil
        try? store.delete()
        saved = nil
    }
}

extension String { var nonEmpty: String? { isEmpty ? nil : self } }
