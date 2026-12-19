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

    public private(set) var phase: Phase = .launching
    /// Present exactly while ``phase`` is `.connected`.
    public private(set) var workspace: WorkspaceStore?
    /// The record of the current login (origin, device name, session id, expiry).
    public private(set) var credential: StoredCredential?
    public private(set) var isLoggingIn = false
    /// A saved login exists (a failed resume can be retried with ``retryResume()``).
    public private(set) var hasSavedLogin = false
    /// Login form fields; pre-filled from the saved login, `--origin=` or the default.
    public var origin: String = CoreOrigin.defaultString
    public var deviceName: String
    public let options: LaunchOptions
    public var appVersion: String { Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0.1.0" }
    /// The sign-in methods the Core at ``origin`` offers (``loadLoginMethods()``); password only until it answers.
    public private(set) var loginMethods = LoginMethods.passwordOnly
    /// The code sent by ``sendSMSCode(phone:)``, answered with ``verifySMSCode(_:)``.
    public private(set) var smsLogin: SMSLogin?
    public private(set) var accountChoice: AccountChoice?
    public private(set) var isSendingCode = false
    /// A browser sign-in waits for the user to finish in the browser.
    public private(set) var isWaitingForBrowser = false

    @ObservationIgnored private let service: LoginService
    @ObservationIgnored private var attempt: Task<Void, Never>?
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
        service = LoginService(store: store ?? KeychainCredentialStore(profile: options.profile), session: session ?? CoreClient.makeSession(), overrideOrigin: override)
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
        let defaults = await service.bootstrap(deviceName: deviceName)
        origin = defaults.origin; deviceName = defaults.name; hasSavedLogin = defaults.hasSavedLogin
        if defaults.hasSavedLogin { await retryResume() } else { phase = .loggedOut(error: launchError) }
    }

    /// Resumes the saved login (also the retry after a network failure).
    public func retryResume() async {
        phase = .resuming
        let task = Task {
            do {
                let connection = try await service.resume()
                if Task.isCancelled { return }
                connect(connection)
            } catch {
                let e = CoreError.wrap(error)
                if e.isCancellation || Task.isCancelled { return }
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
        await service.forget()
        hasSavedLogin = false
        phase = .loggedOut(error: nil)
    }

    /// Password login with the form fields. The caller should clear its password field afterwards.
    public func login(account: String, password: String) async {
        guard !isLoggingIn else { return }
        isLoggingIn = true; defer { isLoggingIn = false }
        let name = deviceName.trimmingCharacters(in: .whitespaces)
        let task = Task {
            do {
                let connection = try await service.login(origin: origin.trimmingCharacters(in: .whitespaces), name: name.isEmpty ? "我的设备" : name, account: account.trimmingCharacters(in: .whitespaces), password: password)
                if !Task.isCancelled { connect(connection) }
            } catch {
                let e = CoreError.wrap(error)
                if !e.isCancellation { phase = .loggedOut(error: e.message) }
            }
        }
        attempt = task
        await task.value
    }

    /// Signs out: tells Core (best effort), deletes the credential, drops all cached content.
    public func logout() async {
        #if os(iOS)
        let pushClient = workspace?.state?.apnsTopic == nil ? nil : workspace?.client
        #endif
        workspace?.clearTodoDrafts()
        workspace?.clearContent(); workspace?.stop(); workspace = nil; credential = nil
        #if os(iOS)
        try? await pushClient?.unregisterPush()
        #endif
        await service.logout()
        hasSavedLogin = false
        phase = .loggedOut(error: nil)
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
        store.clearContent(); store.stop(); workspace = nil; credential = nil
        hasSavedLogin = false
        phase = .loggedOut(error: nil)
    }

    // MARK: Phone, browser and Apple sign-in

    /// Reads which sign-in methods the Core at ``origin`` offers. A failure keeps the current list (submitting then
    /// reports the reason).
    public func loadLoginMethods() async {
        let target = loginOrigin
        guard let methods = try? await service.loginMethods(origin: target), target == loginOrigin else { return }
        loginMethods = methods
    }

    /// Phone sign-in, step 1: texts a code to `phone`. Returns true when it was sent.
    @discardableResult
    public func sendSMSCode(phone: String) async -> Bool {
        guard !isSendingCode, !isLoggingIn else { return false }
        isSendingCode = true; defer { isSendingCode = false }
        do {
            smsLogin = try await service.startSMS(origin: loginOrigin, name: loginName, phone: phone.trimmingCharacters(in: .whitespaces))
            if case .loggedOut(let error?) = phase, !error.isEmpty { phase = .loggedOut(error: nil) }
            return true
        } catch {
            fail(error)
            return false
        }
    }

    /// Phone sign-in, step 2: answers the code of ``smsLogin``. A wrong code can be corrected and sent again.
    public func verifySMSCode(_ code: String) async {
        guard let login = smsLogin, !isLoggingIn, !isSendingCode else { return }
        isLoggingIn = true; defer { isLoggingIn = false }
        do { accept(try await service.verifySMS(login, code: code.trimmingCharacters(in: .whitespaces))) } catch { fail(error) }
    }

    /// Forgets the sent code (another number or server).
    public func cancelSMSLogin() { smsLogin = nil }

    /// Browser sign-in (`provider` is `google`, or `apple` on macOS). `open` shows Core's authorize URL in the system browser and returns false
    /// when it cannot. Core is then polled every `pollIntervalSeconds` until it hands over the session, answers 4xx
    /// (failed, cancelled or expired), the transaction expires, or ``cancelBrowserLogin(error:)``. ``browserReturned()``
    /// polls at once.
    public func loginWithBrowser(provider: String, open: @MainActor (URL) -> Bool) async {
        guard !isLoggingIn else { return }
        isLoggingIn = true
        defer { isLoggingIn = false; isWaitingForBrowser = false; browserLogin = nil }
        let login: BrowserLogin
        do { login = try await service.startBrowser(origin: loginOrigin, name: loginName, provider: provider) } catch { fail(error); return }
        guard open(login.authorizeURL) else { fail(CoreError(kind: .unsupported, message: "无法打开浏览器，请重试")); return }
        browserLogin = login; browserPollNow = false; isWaitingForBrowser = true
        if case .loggedOut(let error?) = phase, !error.isEmpty { phase = .loggedOut(error: nil) }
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
        if let error { phase = .loggedOut(error: error) }
    }

    /// Native Sign in with Apple. `authorize` shows the system sheet for the hashed nonce and returns the credential;
    /// throwing ``CoreError/cancelled`` (the user closed the sheet) ends without an error.
    public func loginWithApple(authorize: @MainActor (String) async throws -> AppleIDCredential) async {
        guard !isLoggingIn else { return }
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
        case .connected(let connection): connect(connection)
        case .chooseAccount(let choice):
            guard case .loggedOut = phase else { return }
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
            connect(try await service.completeChoice(choice, decision: decision))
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
            if let workspace { Task { await workspace.refreshSessionIfNeeded() } }
        } else { workspace?.stop() }
    }

    private func connect(_ connection: Connection) {
        let store = WorkspaceStore(client: connection.client, timing: timing)
        store.cacheSessionID = connection.credential.sessionId
        store.restoreDiskCacheScope()
        store.onSessionEnded = { [weak self] end in self?.sessionEnded(end) }
        store.enableSessionRefresh(expiresAt: connection.credential.expiresAt, coreID: connection.credential.coreId) { [weak self, weak store] granted in
            guard let self, self.workspace === store else { return }
            await self.sessionRefreshed(granted)
        }
        workspace = store; credential = connection.credential; hasSavedLogin = true; smsLogin = nil; accountChoice = nil
        phase = .connected
        store.start()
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

    private func sessionEnded(_ end: SessionEnd) {
        workspace?.stop(); workspace = nil; credential = nil
        if end.deleteCredential { hasSavedLogin = false; Task { await service.forget() } }
        phase = .loggedOut(error: end.message)
    }
}
