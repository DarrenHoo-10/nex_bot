import Foundation
import Observation
#if canImport(UIKit)
import UIKit
#endif

/// Root observable for both apps: login state machine plus the connected ``WorkspaceStore``.
@MainActor @Observable
public final class AppModel {
    public enum Phase: Equatable, Sendable {
        case launching
        /// Resuming a saved login; offer cancel / switch account.
        case resuming
        case loggedOut(error: String?)
        case connected
    }

    /// Resolution state of Step 4 nickname onboarding for the active connected session.
    public enum NicknameRequirement: Equatable, Sendable {
        /// Waiting for persisted session state, `/api/auth/status`, or `/api/state` to confirm whether onboarding is needed.
        case unknown
        /// The signed-in account must set its first nickname before entering the workspace.
        case required
        /// The account already has a nickname (or Core does not require onboarding).
        case satisfied
    }

    public static let nicknameMaxLength = 32

    /// Counts Unicode scalar code points to match Core (`Array.from(trimmed).length` in `shared/user-profile.ts`).
    public static func nicknameScalarCount(_ value: String) -> Int {
        value.unicodeScalars.count
    }

    /// Truncates at whole `Character` boundaries so `unicodeScalars.count <= maxScalars` without splitting grapheme clusters.
    public static func clampNickname(_ value: String, maxScalars: Int = nicknameMaxLength) -> String {
        guard value.unicodeScalars.count > maxScalars else { return value }
        var result = ""
        var scalars = 0
        for character in value {
            let count = character.unicodeScalars.count
            if scalars + count > maxScalars { break }
            result.append(character)
            scalars += count
        }
        return result
    }

    public private(set) var phase: Phase = .launching
    /// Present exactly while ``phase`` is `.connected`.
    public private(set) var workspace: WorkspaceStore?
    /// The record of the current login (origin, device name, session id, expiry).
    public private(set) var credential: StoredCredential?
    public private(set) var isLoggingIn = false
    /// A saved login exists (a failed resume can be retried with ``retryResume()``).
    public private(set) var hasSavedLogin = false
    /// Login form fields; pre-filled from the saved login, `--origin=` or the default.
    public var origin: String = CoreOrigin.defaultString {
        didSet {
            guard origin != oldValue else { return }
            emailLoginAddress = nil
            cancelRegistration()
            cancelSMSLogin()
            cancelBrowserLogin()
            accountChoice = nil
            loginMethods = .passwordOnly
        }
    }
    /// Non-nil on Step 2a (password entry after `continueEmail` returned `"login"` or after registration auto-login degraded).
    public private(set) var emailLoginAddress: String?
    /// Non-nil on Step 2b (create account after `continueEmail` returned `"register"`).
    public private(set) var registration: EmailRegistration?
    public private(set) var isContinuingEmail = false
    public var isRegisteringEmail: Bool { registration?.pending != nil }
    public var deviceName: String
    public let options: LaunchOptions
    public var appVersion: String { Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0.1.0" }
    /// The sign-in methods the Core at ``origin`` offers (``loadLoginMethods()``); password only until it answers.
    public private(set) var loginMethods = LoginMethods.passwordOnly
    /// The code sent by ``sendSMSCode(phone:)``, answered with ``verifySMSCode(_:)``.
    public private(set) var smsLogin: SMSLogin?
    public private(set) var accountChoice: AccountChoice?
    public private(set) var isSendingCode = false
    /// Browser OAuth provider (`"google"` / `"apple"`) while waiting for the user to finish in the browser.
    public private(set) var waitingBrowserProvider: String?
    /// A browser sign-in waits for the user to finish in the browser.
    public var isWaitingForBrowser: Bool { waitingBrowserProvider != nil }
    /// Resolution state of Step 4 nickname onboarding for the current connected session.
    public private(set) var nicknameRequirement: NicknameRequirement = .unknown
    /// True when the signed-in account must finish Step 4 (setting its first nickname) before entering the workspace.
    public var needsNickname: Bool { phase == .connected && nicknameRequirement == .required }
    /// True while connected with an unconfirmed nickname status; keeps workspace hidden behind the launch gate until resolved.
    public var isResolvingNicknameStatus: Bool { phase == .connected && nicknameRequirement == .unknown }
    /// Non-nil when `/api/auth/status` failed while `nicknameRequirement == .unknown`, enabling recoverable retry/logout UI.
    public private(set) var nicknameStatusError: String?
    /// True while ``retryNicknameStatus()`` is actively re-checking `/api/auth/status`.
    public private(set) var isRetryingNicknameStatus = false
    /// True while ``logout()`` teardown is in flight (push unregister + `/api/auth/logout`).
    public private(set) var isLoggingOut = false
    /// Stable identity key for the active connected session (`origin|coreId|sessionId`),
    /// suitable for SwiftUI `.id(...)` so switching accounts resets onboarding view `@State` without resetting mid-logout.
    public private(set) var activeSessionKey: String?
    /// Optional nickname suggested by Core for Step 4 onboarding (e.g. from Google/Apple profile).
    public private(set) var suggestedNickname: String?

    /// True on macOS desktop when the background Daemon owns `/api/auth/refresh` (R05).
    /// Remains false on iOS and no-executor builds.
    @ObservationIgnored public var externalSessionAuthority = false
    /// Authoritative session check callback supplied by the macOS Daemon IPC client (R05).
    @ObservationIgnored public var onCheckSessionAuth: (@MainActor (SessionVersion) async -> SessionAuthResolution)?
    /// Optional startup hook to adopt a fresher session rotated by a running background Daemon while GUI was closed (R05).
    @ObservationIgnored public var onBootstrapExternalSession: (@MainActor () async -> StoredCredential?)?
    /// Explicit callback invoked ONLY when Core/Daemon confirms the active login was invalidated (S2.01 / S2.21).
    /// Carries the exact invalidated `StoredCredential` so stale workspace A callbacks NEVER stop workspace B!
    @ObservationIgnored public var onSessionConfirmedInvalidated: (@MainActor (StoredCredential) async -> Void)?
    /// Opens the workspace with the saved login at launch instead of first waiting for `POST /api/session`; the first sync
    /// verifies the token. Set by the phone app, where that extra round trip kept the launch screen up. The Mac keeps the
    /// explicit check because its background Daemon owns the session.
    @ObservationIgnored public var resumesFromSavedLogin = false
    /// The app opens on the contact list, so the first snapshot is not asked for a chat that nobody sees yet.
    @ObservationIgnored public var opensOnDirectory = false
    /// True ONLY when the current session came from an explicit interactive password login (never inferred from legacy missing `loginGeneration`, S2.24).
    public private(set) var lastLoginWasInteractive = false
    /// True when macOS cold start hit locked Keychain (`-25308`) and is awaiting screen unlock retry (S2.20).
    public private(set) var waitingForKeychainUnlock = false

    @ObservationIgnored private let service: LoginService
    @ObservationIgnored private let urlSession: URLSession
    @ObservationIgnored private var attempt: Task<Void, Never>?
    @ObservationIgnored private var logoutTask: Task<Void, Never>?
    @ObservationIgnored private var loggingOutCredential: StoredCredential?
    @ObservationIgnored private var logoutSerial = 0
    @ObservationIgnored private var browserLogin: BrowserLogin?
    @ObservationIgnored private var browserPollNow = false
    @ObservationIgnored private let launchError: String?
    @ObservationIgnored private let timing: SyncTiming

    /// - Parameters:
    ///   - options: profile and origin override; defaults to the process arguments and environment.
    ///   - store: credential storage; defaults to the Keychain for the profile.
    ///   - session: URLSession override for tests.
    public init(options: LaunchOptions, store: CredentialStore? = nil, session: URLSession? = nil,
                deviceName: String, timing: SyncTiming = SyncTiming()) {
        self.options = options; self.deviceName = deviceName; self.timing = timing
        var override: CoreOrigin?, problem: String?
        do { override = try options.originOverride() } catch let e { problem = (e as? CoreError)?.message ?? "\(e)" }
        launchError = problem
        let resolvedStore: CredentialStore = store ?? (options.fixture ? InMemoryCredentialStore() : KeychainCredentialStore(profile: options.profile))
        let resolvedSession = session ?? CoreClient.makeSession()
        self.urlSession = resolvedSession
        service = LoginService(store: resolvedStore, session: resolvedSession, overrideOrigin: override)
    }

    /// Production setup: process arguments/environment, Keychain store, hostname as device name.
    public convenience init() { self.init(options: LaunchOptions.current, deviceName: AppModel.defaultDeviceName()) }

    /// The device name offered on first login.
    public static func defaultDeviceName() -> String {
        #if canImport(UIKit)
        UIDevice.current.name
        #else
        Host.current().localizedName ?? ProcessInfo.processInfo.hostName
        #endif
    }

    /// Loads the saved login and resumes it. Call once at launch.
    public func start() async {
        guard phase == .launching else { return }
        if externalSessionAuthority, let live = await onBootstrapExternalSession?() {
            _ = await service.applyAuthoritativeSession(live)
        }
        let defaults = await service.bootstrap(deviceName: deviceName, silent: externalSessionAuthority)
        origin = defaults.origin; deviceName = defaults.name; hasSavedLogin = defaults.hasSavedLogin
        waitingForKeychainUnlock = defaults.keychainLocked && !defaults.hasSavedLogin
        if defaults.hasSavedLogin {
            await retryResume()
        } else if waitingForKeychainUnlock {
            phase = .loggedOut(error: "等待系统解锁后恢复登录")
        } else {
            phase = .loggedOut(error: launchError)
        }
    }

    /// Retries silent Keychain bootstrap after macOS screen unlock (S2.20).
    public func retryAfterKeychainUnlock() async {
        await flushDeferredCredentialWriteback()
        guard waitingForKeychainUnlock, phase != .connected else { return }
        let defaults = await service.bootstrap(deviceName: deviceName, silent: true)
        origin = defaults.origin; deviceName = defaults.name; hasSavedLogin = defaults.hasSavedLogin
        waitingForKeychainUnlock = defaults.keychainLocked && !defaults.hasSavedLogin
        if defaults.hasSavedLogin {
            await retryResume()
        } else if !defaults.keychainLocked {
            phase = .loggedOut(error: launchError)
        }
    }

    /// Resumes the saved login (also the retry after a network failure).
    public func retryResume() async {
        emailLoginAddress = nil
        cancelRegistration()
        attempt?.cancel()
        if resumesFromSavedLogin, !externalSessionAuthority, let connection = await service.savedConnection() {
            // A login or an account switch may have finished while the actor answered.
            guard phase != .connected, workspace == nil else { return }
            lastLoginWasInteractive = false
            connect(connection, expectingCore: connection.credential.coreId)
            return
        }
        phase = .resuming
        let task = Task {
            do {
                let connection = try await service.resume()
                if Task.isCancelled { return }
                lastLoginWasInteractive = false
                connect(connection)
            } catch {
                let e = CoreError.wrap(error)
                if e.isCancellation || Task.isCancelled { return }
                // Do not overwrite an active connected session established concurrently (S2.21).
                guard phase != .connected else { return }
                hasSavedLogin = await service.hasSavedLogin
                phase = .loggedOut(error: e.message)
            }
        }
        attempt = task
        await task.value
    }

    /// Cancels a running resume and shows the login form, keeping the saved login.
    public func cancelResume() {
        attempt?.cancel(); attempt = nil
        if phase == .resuming { phase = .loggedOut(error: nil) }
    }

    /// 改用其他账号登录: cancels any resume and deletes the saved login.
    public func switchAccount() async {
        cancelResume()
        await workspace?.libraryDeletions.drain()
        await service.forget()
        hasSavedLogin = false
        nicknameRequirement = .unknown
        nicknameStatusError = nil
        suggestedNickname = nil
        emailLoginAddress = nil
        waitingBrowserProvider = nil
        activeSessionKey = nil
        phase = .loggedOut(error: nil)
    }

    /// Password login with the form fields. The caller should clear its password field afterwards.
    public func login(account: String, password: String) async {
        guard !isLoggingIn, !isLoggingOut, !isContinuingEmail, registration == nil else { return }
        isLoggingIn = true; defer { isLoggingIn = false }
        let name = deviceName.trimmingCharacters(in: .whitespaces)
        let task = Task {
            do {
                let connection = try await service.login(origin: origin.trimmingCharacters(in: .whitespaces), name: name.isEmpty ? "我的设备" : name, account: account.trimmingCharacters(in: .whitespaces), password: password)
                if !Task.isCancelled {
                    lastLoginWasInteractive = true
                    connect(connection)
                }
            } catch {
                let e = CoreError.wrap(error)
                if !e.isCancellation { phase = .loggedOut(error: e.message) }
            }
        }
        attempt = task
        await task.value
    }

    /// Signs out: tells Core (best effort), deletes the credential, drops all cached content.
    /// Teardown is bound to the exact outgoing credential and runs in a model-owned unstructured task so
    /// SwiftUI view dismissal can never cancel `unregisterPush` or `/api/auth/logout`, while a strictly newer
    /// authoritative session arriving mid-logout can cleanly supersede it without leaving a half-logged-out state.
    public func logout() async {
        if let running = logoutTask {
            await running.value
            return
        }
        let ended = credential
        let deletions = workspace?.libraryDeletions
        deletions?.flush()
        #if os(iOS)
        let pushClient = workspace?.state?.apnsTopic == nil ? nil : workspace?.client
        #endif
        workspace?.clearTodoDrafts()
        workspace?.clearContent(); workspace?.invalidateForTeardown(); workspace = nil; credential = nil
        logoutSerial += 1
        let mySerial = logoutSerial
        loggingOutCredential = ended
        isLoggingOut = true
        let task = Task { @MainActor [weak self, service] in
            #if os(iOS)
            try? await pushClient?.unregisterPush()
            #endif
            await deletions?.drain()
            await service.logout(expected: ended)
            guard let self else { return }
            guard self.logoutSerial == mySerial else { return }
            self.isLoggingOut = false
            self.loggingOutCredential = nil
            self.logoutTask = nil
            guard self.workspace == nil, self.credential == nil else { return }
            self.hasSavedLogin = false
            self.nicknameRequirement = .unknown
            self.nicknameStatusError = nil
            self.suggestedNickname = nil
            self.emailLoginAddress = nil
            self.waitingBrowserProvider = nil
            self.activeSessionKey = nil
            self.phase = .loggedOut(error: nil)
        }
        logoutTask = task
        await task.value
    }

    /// 注销账号: Core disables the account at once and deletes its data in the background. On success the local login
    /// is cleared like ``logout()`` (Core has already revoked every session); otherwise Core's error is thrown, e.g. for
    /// the owner of this Core.
    public func deleteAccount() async throws {
        guard let store = workspace else { return }
        try await store.client.deleteAccount()
        await service.forget()
        // No suspension from here on, so a caller can act (the Mac revokes its executor) before observers see the change.
        // The event stream may already have ended the session (401); the content is cleared either way.
        store.clearTodoDrafts()
        store.clearContent(); store.invalidateForTeardown(); workspace = nil; credential = nil
        hasSavedLogin = false
        nicknameRequirement = .unknown
        nicknameStatusError = nil
        suggestedNickname = nil
        emailLoginAddress = nil
        waitingBrowserProvider = nil
        activeSessionKey = nil
        phase = .loggedOut(error: nil)
    }

    /// Completes Step 4 onboarding by setting the account's initial nickname (`POST /api/user/nickname`).
    @discardableResult
    public func completeOnboardingNickname(_ nickname: String) async throws -> UserProfile {
        let trimmed = nickname.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            throw CoreError(kind: .unsupported, message: "请输入昵称")
        }
        guard Self.nicknameScalarCount(trimmed) <= Self.nicknameMaxLength else {
            throw CoreError(kind: .unsupported, message: "昵称不能超过 \(Self.nicknameMaxLength) 个字符")
        }
        guard let store = workspace, let expected = credential else {
            throw CoreError(kind: .unsupported, message: "当前未登录，请重新登录后重试")
        }
        let profile = try await store.updateUserNickname(trimmed)
        // Guard against a concurrent workspace switch while `/api/user/nickname` was in flight (S2.21).
        guard workspace === store else { return profile }
        let stillNeeded = profile.needsNickname ?? false
        applyNicknameRequirement(stillNeeded ? .required : .satisfied, for: expected, persist: false)
        await service.persistOnboardingState(for: expected, needsNickname: stillNeeded, suggestedNickname: stillNeeded ? suggestedNickname : nil)
        return profile
    }

    /// Retries `/api/auth/status` (and workspace sync if still unloaded) after onboarding status resolution failed.
    public func retryNicknameStatus() async {
        guard phase == .connected, isResolvingNicknameStatus, !isRetryingNicknameStatus, let store = workspace else { return }
        isRetryingNicknameStatus = true
        defer { isRetryingNicknameStatus = false }
        await store.loadAccount()
        if workspace === store, store.state == nil {
            store.scheduleRefresh(after: 0)
        }
    }

    // MARK: Unified email continue & registration

    public static func isValidEmail(_ value: String) -> Bool {
        EmailRegistration.isValidEmail(value)
    }

    /// Step 1 email continue (`POST /api/auth/email/continue`): routes to Step 2a (password login)
    /// or Step 2b (account creation with verification code already sent).
    @discardableResult
    public func continueEmail(_ rawEmail: String) async -> EmailContinueOutcome? {
        guard case .loggedOut = phase, accountChoice == nil,
              !isLoggingIn, !isSendingCode, !isContinuingEmail, !isRegisteringEmail else { return nil }
        let trimmed = rawEmail.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard Self.isValidEmail(trimmed) else {
            phase = .loggedOut(error: "请输入有效的邮箱地址")
            return nil
        }
        isContinuingEmail = true
        phase = .loggedOut(error: nil)
        let target = loginOrigin
        defer { isContinuingEmail = false }
        do {
            let outcome = try await service.continueEmail(origin: target, email: trimmed)
            guard !Task.isCancelled, target == loginOrigin, case .loggedOut = phase else { return nil }
            switch outcome {
            case .login(let normalized):
                cancelRegistration()
                emailLoginAddress = normalized
                phase = .loggedOut(error: nil)
            case .register(let normalized, let resendAfterSeconds):
                emailLoginAddress = nil
                cancelSMSLogin()
                registration = EmailRegistration(email: normalized, resendAfterSeconds: resendAfterSeconds)
                phase = .loggedOut(error: nil)
            }
            return outcome
        } catch {
            guard target == loginOrigin else { return nil }
            fail(error)
            return nil
        }
    }

    /// Returns from Step 2a (password) or Step 2b (create account) to Step 1 (unified entry).
    public func cancelEmailStep() {
        guard !isLoggingIn, !isContinuingEmail else { return }
        emailLoginAddress = nil
        cancelRegistration()
        if case .loggedOut = phase { phase = .loggedOut(error: nil) }
    }

    public func cancelRegistration() {
        guard let registration else { return }
        registration.clear()
        self.registration = nil
        cancelSMSLogin()
        if case .loggedOut = phase { phase = .loggedOut(error: nil) }
    }

    /// Switching login methods keeps drafts and deadlines but dismisses any displayed error.
    public func clearLoginError() {
        registration?.clearError()
        if case .loggedOut(let error?) = phase, !error.isEmpty { phase = .loggedOut(error: nil) }
    }

    @discardableResult
    public func performRegistration(_ action: EmailRegistration.Action) -> Task<Void, Never>? {
        guard let registration, case .loggedOut = phase, accountChoice == nil,
              !isLoggingIn, !isSendingCode, !isContinuingEmail else { return nil }
        phase = .loggedOut(error: nil)
        return registration.perform(action, service: service, origin: loginOrigin, name: loginName) { [weak self, weak registration] outcome in
            guard let self, let registration, self.registration === registration, case .loggedOut = self.phase else { return }
            switch outcome {
            case .connected(let connection):
                self.lastLoginWasInteractive = true
                self.connect(connection)
            case .autoLoginFailed(let email):
                self.cancelRegistration()
                self.emailLoginAddress = email
                self.phase = .loggedOut(error: "账号已创建，请输入密码登录")
            }
        }
    }

    // MARK: Phone, browser and Apple sign-in

    /// Reads which sign-in methods the Core at ``origin`` offers. A failure keeps the current list (submitting then
    /// reports the reason).
    public func loadLoginMethods() async {
        let target = loginOrigin
        guard let methods = try? await service.loginMethods(origin: target), !Task.isCancelled, target == loginOrigin else { return }
        loginMethods = methods
    }

    /// Phone sign-in, step 1: texts a code to `phone`. Returns true when it was sent.
    @discardableResult
    public func sendSMSCode(phone: String) async -> Bool {
        guard !isSendingCode, !isLoggingIn, !isContinuingEmail, !isRegisteringEmail else { return false }
        isSendingCode = true; defer { isSendingCode = false }
        let target = loginOrigin, draft = registration
        do {
            let sent = try await service.startSMS(origin: target, name: loginName, phone: phone.trimmingCharacters(in: .whitespaces))
            guard target == loginOrigin, registration === draft else { return false }
            smsLogin = sent
            clearLoginError()
            return true
        } catch {
            guard target == loginOrigin, registration === draft else { return false }
            fail(error)
            return false
        }
    }

    public static func smsCodeInput(_ text: String) -> String {
        String(text.lazy.filter { $0.isASCII && $0.isNumber }.prefix(6))
    }

    public static func isValidSMSCode(_ code: String) -> Bool {
        code.count == 6 && smsCodeInput(code) == code
    }

    /// Phone sign-in, step 2: answers the code of ``smsLogin``. A wrong code can be corrected and sent again.
    public func verifySMSCode(_ code: String) async {
        guard let login = smsLogin, !isLoggingIn, !isSendingCode, !isContinuingEmail, !isRegisteringEmail, Self.isValidSMSCode(code) else { return }
        isLoggingIn = true; defer { isLoggingIn = false }
        do { accept(try await service.verifySMS(login, code: code)) } catch { fail(error) }
    }

    /// Forgets the sent code (another number or server).
    public func cancelSMSLogin() { smsLogin = nil }

    /// Browser sign-in (`provider` is `google`, or `apple` on macOS). `open` shows Core's authorize URL in the system browser and returns false
    /// when it cannot. Core is then polled every `pollIntervalSeconds` until it hands over the session, answers 4xx
    /// (failed, cancelled or expired), the transaction expires, or ``cancelBrowserLogin(error:)``. ``browserReturned()``
    /// polls at once.
    public func loginWithBrowser(provider: String, open: @MainActor (URL) -> Bool) async {
        guard !isLoggingIn, !isContinuingEmail, !isRegisteringEmail else { return }
        isLoggingIn = true
        defer { isLoggingIn = false; waitingBrowserProvider = nil; browserLogin = nil }
        let login: BrowserLogin
        do { login = try await service.startBrowser(origin: loginOrigin, name: loginName, provider: provider) } catch { fail(error); return }
        guard open(login.authorizeURL) else { fail(CoreError(kind: .unsupported, message: "无法打开浏览器，请重试")); return }
        browserLogin = login; browserPollNow = false; waitingBrowserProvider = provider
        clearLoginError()
        let interval = login.pollInterval > 0 ? min(login.pollInterval, 30) : 2
        let expires = Date(timeIntervalSince1970: login.pending.expiresAt / 1000)
        let deadline = expires > Date() ? expires : Date().addingTimeInterval(600)
        var next = Date().addingTimeInterval(interval)
        var allowWake = true
        var consecutive429 = 0
        var consecutive5xx = 0
        while browserLogin == login {
            let now = Date()
            if now >= deadline { fail(CoreError(kind: .unsupported, message: "登录已超时，请重试")); return }
            if (allowWake && browserPollNow) || now >= next {
                browserPollNow = false
                allowWake = true
                var wait = interval
                do {
                    // A session that arrives after a cancel is still used: the user did sign in, and it is already saved.
                    if let outcome = try await service.pollBrowser(login) {
                        if case .chooseAccount = outcome, browserLogin != login { return }
                        accept(outcome)
                        return
                    }
                    consecutive429 = 0
                    consecutive5xx = 0
                } catch {
                    let e = CoreError.wrap(error)
                    if e.isCancellation { return }
                    if let status = e.status {
                        if status == 429 {
                            consecutive429 += 1
                            consecutive5xx = 0
                            if consecutive429 > 3 { fail(e); return }
                            wait = max(interval, min(4, Double(1 + consecutive429)))
                            allowWake = false
                        } else if (500..<600).contains(status) {
                            consecutive5xx += 1
                            consecutive429 = 0
                            if consecutive5xx > 5 { fail(e); return }
                            wait = max(interval, min(8, Double(consecutive5xx * 2)))
                            allowWake = false
                        } else if (400..<500).contains(status) {
                            // Core answered: failed, cancelled or expired.
                            fail(e)
                            return
                        }
                    }
                    // Network trouble (status == nil) keeps polling until the deadline.
                }
                next = Date().addingTimeInterval(wait)
            }
            do { try await Task.sleep(for: .milliseconds(200)) } catch { return }
        }
    }

    /// The browser page sent the user back to NexBot: poll now rather than at the next interval.
    public func browserReturned() { if browserLogin != nil { browserPollNow = true } }

    /// Stops waiting for the browser (closed by the user, or it failed with `error`).
    public func cancelBrowserLogin(error: String? = nil) {
        guard browserLogin != nil else { return }
        browserLogin = nil
        waitingBrowserProvider = nil
        if let error { phase = .loggedOut(error: error) }
    }

    /// Native Sign in with Apple. `authorize` shows the system sheet for the hashed nonce and returns the credential;
    /// throwing ``CoreError/cancelled`` (the user closed the sheet) ends without an error.
    public func loginWithApple(authorize: @MainActor (String) async throws -> AppleIDCredential) async {
        guard !isLoggingIn, !isContinuingEmail, !isRegisteringEmail else { return }
        isLoggingIn = true; defer { isLoggingIn = false }
        do {
            let login = try await service.startApple(origin: loginOrigin, name: loginName)
            let credential = try await authorize(login.hashedNonce)
            accept(try await service.finishApple(login, credential: credential))
        } catch {
            if CoreError.wrap(error).isCancellation, phase != .connected { phase = .loggedOut(error: nil) } else { fail(error) }
        }
    }

    private func accept(_ outcome: LoginOutcome) {
        switch outcome {
        case .connected(let connection):
            lastLoginWasInteractive = true
            connect(connection)
        case .chooseAccount(let choice):
            guard case .loggedOut = phase else { return }
            emailLoginAddress = nil
            waitingBrowserProvider = nil
            cancelRegistration()
            smsLogin = nil
            accountChoice = choice
            phase = .loggedOut(error: nil)
        }
    }

    public func cancelAccountChoice() {
        guard accountChoice != nil, !isLoggingIn else { return }
        accountChoice = nil
        phase = .loggedOut(error: nil)
    }

    /// A rejected password leaves the verified step intact. Only a session goes through connect(_:).
    public func completeAccountChoice(_ decision: AccountDecision) async throws {
        guard let choice = accountChoice, !isLoggingIn else { return }
        guard Date().timeIntervalSince1970 * 1000 < choice.pending.expiresAt else {
            accountChoice = nil
            phase = .loggedOut(error: "验证已过期，请重新登录")
            return
        }
        isLoggingIn = true; defer { isLoggingIn = false }
        do {
            var connection = try await service.completeChoice(choice, decision: decision)
            var resolvedNeedsNickname: Bool?
            var resolvedSuggestedNickname: String?
            if case .register = decision, connection.needsNickname == nil,
               let status = try? await connection.client.authStatus(), status.authenticated {
                resolvedNeedsNickname = status.needsNickname ?? false
                resolvedSuggestedNickname = resolvedNeedsNickname == true ? status.suggestedNickname : nil
                var updatedCred = connection.credential
                updatedCred.needsNickname = resolvedNeedsNickname
                updatedCred.suggestedNickname = resolvedSuggestedNickname
                connection = Connection(
                    credential: updatedCred,
                    client: connection.client,
                    needsNickname: resolvedNeedsNickname,
                    suggestedNickname: resolvedSuggestedNickname
                )
            }
            if let known = resolvedNeedsNickname {
                await service.persistOnboardingState(for: connection.credential, needsNickname: known, suggestedNickname: resolvedSuggestedNickname)
            }
            lastLoginWasInteractive = true
            connect(connection)
        } catch {
            let failure = CoreError.wrap(error)
            if failure.status == 409 || failure.status == 410 || failure.status == 401 || failure.kind == .identityChanged {
                accountChoice = nil
                let text = failure.message.trimmingCharacters(in: .whitespacesAndNewlines)
                let fallback: String
                switch failure.status {
                case 409: fallback = "此登录方式已绑定其他账号，请重新登录"
                case 410: fallback = "验证已过期，请重新登录"
                case 401: fallback = "登录事务无效或已过期，请重新登录"
                default: fallback = failure.message
                }
                let generic = failure.status.map(CoreError.statusText)
                let shown = (!text.isEmpty && text != generic) ? text : fallback
                phase = .loggedOut(error: shown)
            } else {
                throw failure
            }
        }
    }

    private var loginOrigin: String { origin.trimmingCharacters(in: .whitespaces) }
    private var loginName: String {
        let name = deviceName.trimmingCharacters(in: .whitespaces)
        return name.isEmpty ? "我的设备" : name
    }

    /// Shows a login failure on the form (never over a connected workspace).
    private func fail(_ error: Error) {
        let e = CoreError.wrap(error)
        guard !e.isCancellation, phase != .connected else { return }
        phase = .loggedOut(error: e.message)
    }

    /// iOS: pass `scenePhase == .active`. Returning reopens the stream and checks its sync revision.
    public func setForeground(_ active: Bool) {
        if active {
            workspace?.start()
            if isResolvingNicknameStatus, nicknameStatusError != nil {
                Task { await retryNicknameStatus() }
            }
            if let workspace { Task { await workspace.refreshSessionIfNeeded() } }
        } else { workspace?.stop() }
    }

    private func applyNicknameRequirement(
        _ next: NicknameRequirement,
        suggested: String? = nil,
        for expected: StoredCredential,
        persist: Bool
    ) {
        guard credential?.sameIdentity(as: expected) == true else { return }
        nicknameRequirement = next
        switch next {
        case .required:
            nicknameStatusError = nil
            if let suggested { suggestedNickname = suggested }
            let resolvedSuggested = suggestedNickname
            if var cred = credential, cred.sameIdentity(as: expected) {
                cred.needsNickname = true
                cred.suggestedNickname = resolvedSuggested
                credential = cred
            }
            if persist {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    await self.service.persistOnboardingState(for: expected, needsNickname: true, suggestedNickname: resolvedSuggested)
                }
            }
        case .satisfied:
            nicknameStatusError = nil
            suggestedNickname = nil
            if var cred = credential, cred.sameIdentity(as: expected) {
                cred.needsNickname = false
                cred.suggestedNickname = nil
                credential = cred
            }
            if persist {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    await self.service.persistOnboardingState(for: expected, needsNickname: false, suggestedNickname: nil)
                }
            }
        case .unknown:
            suggestedNickname = nil
        }
    }

    private func connect(_ connection: Connection, expectingCore coreID: String? = nil) {
        cancelRegistration()
        emailLoginAddress = nil
        waitingBrowserProvider = nil
        let initialRequirement: NicknameRequirement
        if let known = connection.needsNickname {
            initialRequirement = known ? .required : .satisfied
        } else {
            initialRequirement = .unknown
        }
        nicknameRequirement = initialRequirement
        nicknameStatusError = nil
        suggestedNickname = initialRequirement == .required ? connection.suggestedNickname : nil
        workspace?.invalidateForTeardown()
        let store = WorkspaceStore(client: connection.client, timing: timing, chatVisible: !opensOnDirectory)
        store.unverifiedCoreID = coreID
        store.cacheSessionID = connection.credential.sessionId
        store.restoreDiskCacheScope()
        store.externalSessionAuthority = externalSessionAuthority
        _ = store.applyExternalSession(connection.credential)
        let expectedCredential = connection.credential
        store.onSessionEnded = { [weak self, weak store] end in
            guard let self, let store, self.workspace === store else { return }
            self.sessionEnded(end, expected: expectedCredential)
        }
        store.onAccountStatusLoaded = { [weak self, weak store] status in
            guard let self, let store, self.workspace === store else { return }
            let required: Bool
            if let needs = status.needsNickname {
                required = needs
            } else {
                required = (self.nicknameRequirement == .required)
            }
            self.applyNicknameRequirement(
                required ? .required : .satisfied,
                suggested: required ? status.suggestedNickname : nil,
                for: expectedCredential,
                persist: true
            )
        }
        store.onAccountStatusUnavailable = { [weak self, weak store] in
            guard let self, let store, self.workspace === store, self.nicknameRequirement == .unknown else { return }
            self.applyNicknameRequirement(.satisfied, for: expectedCredential, persist: true)
        }
        store.onAccountStatusFailed = { [weak self, weak store] error in
            guard let self, let store, self.workspace === store, self.nicknameRequirement == .unknown else { return }
            self.nicknameStatusError = error.message
        }
        store.onUserProfileUpdated = { [weak self, weak store] profile in
            guard let self, let store, self.workspace === store else { return }
            if let needs = profile.needsNickname {
                self.applyNicknameRequirement(needs ? .required : .satisfied, for: expectedCredential, persist: true)
            }
        }
        if externalSessionAuthority {
            store.onAuthCheckRequired = { [weak self, weak store] version in
                guard let self, let store, self.workspace === store else {
                    return .invalidated(reason: WorkspaceStore.expiredMessage)
                }
                return await self.resolveExternalAuthCheck(forStore: store, expected: expectedCredential, forVersion: version)
            }
        } else {
            store.enableSessionRefresh(expiresAt: connection.credential.expiresAt, coreID: connection.credential.coreId) { [weak self, weak store] granted in
                guard let self, self.workspace === store else { return }
                await self.sessionRefreshed(granted)
            }
        }
        workspace = store; credential = connection.credential; hasSavedLogin = true; smsLogin = nil; accountChoice = nil
        activeSessionKey = "\(connection.credential.origin)|\(connection.credential.coreId)|\(connection.credential.sessionId)"
        phase = .connected
        store.start()
    }

    /// Monotonically applies a rotated or switched session pushed by the background Daemon (R05 / S2.21).
    /// - Same `(origin, coreId, sessionId)`: swaps bearer token in place and reopens SSE.
    /// - Different `(origin, coreId, sessionId)` while connected: tears down old workspace/caches/authCheckTask
    ///   and constructs a fresh `CoreClient` targeting the new origin so the new token is NEVER sent to the old Core!
    @discardableResult
    public func applyAuthoritativeSession(_ updated: StoredCredential) -> Bool {
        if let current = credential, current.version > updated.version {
            return false
        }
        if let ended = loggingOutCredential {
            // Ignore late snapshots of the outgoing session (or older generations) while logout is in flight.
            if updated.sameIdentity(as: ended) && updated.version <= ended.version {
                return false
            }
            if !updated.sameIdentity(as: ended) && ended.version > SessionVersion() && updated.version <= ended.version {
                return false
            }
        }
        var merged = updated
        if let current = credential, current.sameIdentity(as: updated) {
            if merged.needsNickname == nil {
                merged.needsNickname = current.needsNickname
            }
            if merged.suggestedNickname == nil, merged.needsNickname == true {
                merged.suggestedNickname = current.suggestedNickname
            }
        }
        let supersedingLogout = isLoggingOut
        if supersedingLogout {
            logoutSerial += 1
            isLoggingOut = false
            loggingOutCredential = nil
            logoutTask = nil
        }
        credential = merged
        origin = merged.origin
        hasSavedLogin = true
        waitingForKeychainUnlock = false
        if let workspace {
            if !workspace.applyExternalSession(merged) {
                // Cross-origin / cross-Core / cross-session switch: permanently invalidate old store so late
                // auth checks from A can NEVER clear or stop B (S2.21)!
                attempt?.cancel(); attempt = nil
                workspace.invalidateForTeardown()
                workspace.clearTodoDrafts()
                workspace.clearContent()
                self.workspace = nil
                lastLoginWasInteractive = false
                if let parsedOrigin = try? CoreOrigin(merged.origin) {
                    let freshClient = CoreClient(origin: parsedOrigin, token: merged.token, session: urlSession)
                    connect(Connection(
                        credential: merged,
                        client: freshClient,
                        needsNickname: merged.needsNickname,
                        suggestedNickname: merged.suggestedNickname
                    ))
                } else {
                    nicknameRequirement = .unknown
                    nicknameStatusError = nil
                    suggestedNickname = nil
                    activeSessionKey = nil
                    phase = .loggedOut(error: "Core 地址无效，请重新登录")
                }
            }
        } else if supersedingLogout {
            // A strictly newer session arrived while logout had already torn down the outgoing workspace:
            // explicitly mount and connect the new workspace so phase/workspace/activeSessionKey stay consistent.
            attempt?.cancel(); attempt = nil
            lastLoginWasInteractive = false
            if let parsedOrigin = try? CoreOrigin(merged.origin) {
                let freshClient = CoreClient(origin: parsedOrigin, token: merged.token, session: urlSession)
                connect(Connection(
                    credential: merged,
                    client: freshClient,
                    needsNickname: merged.needsNickname,
                    suggestedNickname: merged.suggestedNickname
                ))
            } else {
                nicknameRequirement = .unknown
                nicknameStatusError = nil
                suggestedNickname = nil
                activeSessionKey = nil
                phase = .loggedOut(error: "Core 地址无效，请重新登录")
            }
        }
        let wasResuming = (phase == .resuming)
        Task { @MainActor [weak self] in
            guard let self else { return }
            _ = await self.service.applyAuthoritativeSession(merged)
            // If an authoritative snapshot superseded an in-flight resume, re-run resume with the newer token
            // instead of leaving phase stranded in `.resuming` (S2.21).
            if wasResuming && self.phase == .resuming {
                await self.retryResume()
            }
        }
        return true
    }

    /// Flushes any deferred Keychain writeback once macOS unlocks, verifying `loginGeneration` still matches (P1-03).
    /// Also adopts any same-identity disk onboarding flags or suggested nickname backfilled by `flushDeferredWriteback()`.
    public func flushDeferredCredentialWriteback() async {
        _ = await service.flushDeferredWriteback()
        guard let synced = await service.currentSavedCredential,
              let active = credential,
              active.sameIdentity(as: synced)
        else { return }
        if nicknameRequirement == .unknown, let known = synced.needsNickname {
            applyNicknameRequirement(known ? .required : .satisfied, suggested: synced.suggestedNickname, for: active, persist: false)
        } else if nicknameRequirement == .required, suggestedNickname == nil, let suggested = synced.suggestedNickname {
            applyNicknameRequirement(.required, suggested: suggested, for: active, persist: false)
        }
    }

    /// Consulted by CLI stream 4401 handlers before forcing refresh or ending login (R05).
    public func verifyOrRefreshAuth() async -> Bool {
        guard let workspace else { return false }
        if externalSessionAuthority {
            let res = await workspace.verifyAuthWithAuthority(forVersion: workspace.sessionVersion)
            switch res {
            case .useNewerToken, .valid:
                await workspace.refresh()
                return workspace.connection == .connected
            case .networkError, .invalidated:
                return false
            }
        }
        await workspace.refresh()
        return workspace.connection == .connected
    }

    private func resolveExternalAuthCheck(
        forStore store: WorkspaceStore,
        expected: StoredCredential,
        forVersion version: SessionVersion
    ) async -> SessionAuthResolution {
        guard self.workspace === store, self.credential?.sameIdentity(as: expected) == true else {
            return .invalidated(reason: WorkspaceStore.expiredMessage)
        }
        guard let checker = onCheckSessionAuth else {
            return .invalidated(reason: WorkspaceStore.expiredMessage)
        }
        let resolution = await checker(version)
        // Re-verify active store & identity AFTER await so a stale A check never mutates B (S2.21).
        guard self.workspace === store, self.credential?.sameIdentity(as: expected) == true else {
            return .invalidated(reason: WorkspaceStore.expiredMessage)
        }
        if case .useNewerToken(let cred) = resolution {
            _ = applyAuthoritativeSession(cred)
        }
        return resolution
    }

    /// The token was rotated: publish the new credential (``credential`` changes, so observers such as the Mac
    /// executor can restart with the new token) and save it. A failed keychain write keeps the in-memory login.
    private func sessionRefreshed(_ granted: LoginSession) async {
        guard var updated = credential else { return }
        updated.token = granted.token; updated.expiresAt = granted.expiresAt
        if !granted.sessionId.isEmpty { updated.sessionId = granted.sessionId }
        credential = updated
        _ = try? await service.persistRefreshed(granted)
    }

    private func sessionEnded(_ end: SessionEnd, expected: StoredCredential) {
        guard let activeCred = credential, activeCred.sameIdentity(as: expected) else { return }
        workspace?.invalidateForTeardown(); workspace = nil; credential = nil
        nicknameRequirement = .unknown
        nicknameStatusError = nil
        suggestedNickname = nil
        emailLoginAddress = nil
        waitingBrowserProvider = nil
        activeSessionKey = nil
        if end.deleteCredential {
            hasSavedLogin = false
            let invalidated = activeCred
            Task { @MainActor [weak self] in
                guard let self, self.credential == nil else { return }
                await self.service.forget()
            }
            if let onConfirmed = onSessionConfirmedInvalidated {
                Task { await onConfirmed(invalidated) }
            }
        }
        phase = .loggedOut(error: end.message)
    }
}
