import SwiftUI
import AuthenticationServices
import NexClientKit
#if os(macOS)
import AppKit
#else
import UIKit
#endif

/// The form of the login card: 手机号 (default when the Core offers it) or 邮箱 + 密码.
enum LoginMode: Hashable {
    case phone, password

    /// The chosen mode while the Core offers it, else the default.
    static func current(_ chosen: LoginMode?, _ methods: LoginMethods) -> LoginMode {
        switch chosen {
        case .phone? where methods.sms: return .phone
        case .password? where methods.password: return .password
        default: return methods.sms ? .phone : .password
        }
    }
}

/// 获取验证码 with the resend countdown of the code sent to `phone`.
struct SMSCodeButton: View {
    let model: AppModel
    let phone: String
    let action: () -> Void

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            let number = phone.trimmingCharacters(in: .whitespaces)
            let sent = model.smsLogin.flatMap { $0.phone == number ? $0 : nil }
            let wait = sent?.resendWait(at: context.date) ?? 0
            let enabled = !number.isEmpty && wait == 0 && !model.isSendingCode && !model.isLoggingIn
            Button(action: action) {
                Text(title(sent: sent != nil, wait: wait))
                    .font(Self.codeFont).monospacedDigit()
                    .foregroundStyle(enabled ? Theme.brand : Theme.muted)
                    .fixedSize()
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(!enabled)
        }
    }

    private func title(sent: Bool, wait: Int) -> String {
        if model.isSendingCode { return "发送中…" }
        if wait > 0 { return "\(wait) 秒后重发" }
        return sent ? "重新获取" : "获取验证码"
    }

    #if os(macOS)
    private static let codeFont = Theme.font(13, weight: .medium)
    #else
    private static let codeFont = Font.footnote.weight(.semibold)
    #endif
}

/// Google and Apple below the login form, shown only for what the Core offers. Google always uses the system browser;
/// Apple is native on iOS (`apple`) and uses the system browser on macOS (`browser:apple`, see `LoginMethods.AppleFlow`).
struct ExternalSignIn: View {
    let model: AppModel
    @State private var browser = BrowserSignIn()
    #if os(iOS)
    @State private var apple = AppleSignIn()
    #else
    @Environment(\.colorScheme) private var scheme
    #endif

    private var busy: Bool { model.isLoggingIn || model.isSendingCode }

    var body: some View {
        let methods = model.loginMethods
        if methods.google || methods.apple {
            VStack(spacing: 12) {
                HStack(spacing: 12) {
                    Rectangle().fill(Theme.borderStrong).frame(height: 1)
                    Text("或").font(Self.smallFont).foregroundStyle(Theme.muted)
                    Rectangle().fill(Theme.borderStrong).frame(height: 1)
                }
                if model.isWaitingForBrowser {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text("正在浏览器中登录…").font(Self.smallFont).foregroundStyle(Theme.muted)
                        Spacer(minLength: 0)
                        Button("取消", action: cancelBrowser)
                            .buttonStyle(.plain).font(Self.smallFont.weight(.semibold)).foregroundStyle(Theme.brand)
                    }
                    .frame(height: 44)
                } else {
                    if methods.google {
                        Button { signInWithBrowser("google") } label: {
                            Text("使用 Google 登录").font(Self.labelFont).foregroundStyle(Theme.foreground)
                                .frame(maxWidth: .infinity).frame(height: 44)
                                .background(Theme.card, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.borderStrong))
                                .contentShape(Rectangle())
                        }
                        .plainActionFeedback()
                        .disabled(busy).opacity(busy ? 0.5 : 1)
                    }
                    if methods.apple {
                        #if os(iOS)
                        AppleIDButton(action: signInWithApple)
                            .frame(maxWidth: .infinity).frame(height: 44)
                            .opacity(busy ? 0.5 : 1).allowsHitTesting(!busy)
                        #else
                        Button { signInWithBrowser("apple") } label: { appleBrowserLabel }
                            .plainActionFeedback()
                            .disabled(busy).opacity(busy ? 0.5 : 1)
                        #endif
                    }
                }
            }
        }
    }

    #if os(macOS)
    private static let smallFont = Theme.font(12)
    private static let labelFont = Theme.font(14, weight: .semibold)

    /// Apple's black button (white in dark mode) with the Apple logo, for the browser flow: the system
    /// `ASAuthorizationAppleIDButton` belongs to the native flow, which needs an entitlement this app does not carry.
    private var appleBrowserLabel: some View {
        let dark = scheme == .dark
        return HStack(spacing: 6) {
            Image(systemName: "applelogo").font(Self.labelFont)
            Text("通过 Apple 登录").font(Self.labelFont)
        }
        .foregroundStyle(dark ? Color.black : Color.white)
        .frame(maxWidth: .infinity).frame(height: 44)
        .background(dark ? Color.white : Color.black, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
    #else
    private static let smallFont = Font.footnote
    private static let labelFont = Font.body.weight(.semibold)
    #endif

    /// Google everywhere, Apple on macOS: `provider` is `google` or `apple`.
    private func signInWithBrowser(_ provider: String) {
        guard !busy else { return }
        // The sheet's end handler is @Sendable: it holds the main-actor objects, not this view.
        let app = self.model, sheet = self.browser
        Task {
            await app.loginWithBrowser(provider: provider) { url in
                sheet.open(url) { end in
                    switch end {
                    case .returned: app.browserReturned()
                    case .closed: app.cancelBrowserLogin()
                    case .failed: app.cancelBrowserLogin(error: "浏览器登录未完成，请重试")
                    }
                }
            }
            // Signed in, failed or expired: close the browser sheet if it is still up.
            sheet.cancel()
        }
    }

    private func cancelBrowser() {
        model.cancelBrowserLogin()
        browser.cancel()
    }

    #if os(iOS)
    private func signInWithApple() {
        guard !busy else { return }
        Task { await model.loginWithApple { hashedNonce in try await apple.authorize(hashedNonce: hashedNonce) } }
    }
    #endif
}

// MARK: - Verified identity without a NexBot account

extension AccountProvider {
    var title: String {
        switch self {
        case .phone: "手机号"
        case .google: "Google"
        case .apple: "Apple"
        }
    }
}

struct AccountChoiceView: View {
    let model: AppModel
    let choice: AccountChoice
    private enum Step { case choose, link, register }
    @State private var step = Step.choose
    @State private var email = ""
    @State private var password = ""
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            switch step {
            case .choose:
                Text(choice.provider == .phone ? "这个号码还没有账号" : "此 \(choice.provider.title) 账号尚未绑定").font(.headline)
                if let phone = choice.phone { Text(verbatim: phone).font(.subheadline) }
                Text("如果你以前用邮箱登录，绑定原账号就能继续使用原来的聊天和记忆。")
                    .font(.callout).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                action("用原邮箱登录并绑定") { step = .link }
                Button { step = .register } label: { Text("注册新账号").frame(maxWidth: .infinity) }
                    .buttonStyle(.bordered)
            case .link:
                Text("用原邮箱登录并绑定").font(.headline)
                TextField("原账号邮箱", text: $email)
                    .textContentType(.username).autocorrectionDisabled()
                    #if os(iOS)
                    .keyboardType(.emailAddress).textInputAutocapitalization(.never)
                    #endif
                SecureField("原账号密码", text: $password).textContentType(.password)
                    .onSubmit(link)
                action("登录并绑定", perform: link).disabled(!canLink)
            case .register:
                Text("注册独立账号？").font(.headline)
                Text("新工作区不包含原账号的聊天、记忆和文件。")
                    .font(.callout).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                action("改为绑定原账号") { error = nil; step = .link }
                Button { submit(.register) } label: { Text("确认注册新账号").frame(maxWidth: .infinity) }
                    .buttonStyle(.bordered)
            }
            if let error { Text(error).font(.callout).foregroundStyle(Theme.danger) }
            HStack {
                if step != .choose {
                    Button("上一步") { password = ""; error = nil; step = .choose }
                }
                Spacer()
                if model.isLoggingIn { ProgressView().controlSize(.small) }
                Button("取消", role: .cancel) { password = ""; model.cancelAccountChoice() }
            }
            .buttonStyle(.plain).foregroundStyle(Theme.muted)
        }
        .controlSize(.large).textFieldStyle(.roundedBorder).tint(Theme.brand)
        .disabled(model.isLoggingIn)
    }

    private func action(_ title: String, perform: @escaping () -> Void) -> some View {
        Button(action: perform) { Text(title).frame(maxWidth: .infinity) }.buttonStyle(.borderedProminent)
    }

    private var canLink: Bool { !email.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !password.isEmpty }

    private func link() {
        guard canLink else { return }
        let secret = password
        password = ""
        submit(.link(email: email, password: secret))
    }

    private func submit(_ decision: AccountDecision) {
        error = nil
        Task {
            do { try await model.completeAccountChoice(decision) }
            catch {
                let failure = CoreError.wrap(error)
                if case .link = decision, failure.status == 400 {
                    let text = failure.message.trimmingCharacters(in: .whitespacesAndNewlines)
                    self.error = (!text.isEmpty && text != CoreError.statusText(400)) ? text : "原邮箱或密码不正确，请重新输入"
                } else {
                    self.error = failure.message
                }
            }
        }
    }
}

// MARK: - Browser sign-in

enum BrowserSignInEnd: Sendable {
    /// The page sent the user back to `nexbot://auth/complete` (no credential in it): time to poll.
    case returned
    /// The user closed the browser sheet or declined to open it.
    case closed
    case failed
}

/// The system browser sheet (`ASWebAuthenticationSession`, shared cookies) of a Core browser sign-in. Its end only
/// wakes or stops the poll: the session itself always comes from Core.
@MainActor
final class BrowserSignIn {
    private var session: ASWebAuthenticationSession?
    private var anchor: WebAnchorProvider?
    private var generation = 0
    private(set) var result: BrowserSignInEnd?

    /// Shows `url`; false when the sheet cannot be shown. `ended` is not called after ``cancel()``.
    func open(_ url: URL, ended: @escaping @MainActor @Sendable (BrowserSignInEnd) -> Void = { _ in }) -> Bool {
        cancel()
        let run = generation
        let deliver: @MainActor @Sendable (BrowserSignInEnd) -> Void = { [weak self] end in
            guard let self, self.generation == run else { return }
            self.session = nil; self.anchor = nil
            self.result = end
            ended(end)
        }
        // AuthenticationServices may call back on any thread: the handler is not main-actor isolated.
        let session = ASWebAuthenticationSession(url: url, callbackURLScheme: "nexbot") { @Sendable callbackURL, error in
            let end: BrowserSignInEnd
            if callbackURL != nil { end = .returned }
            else if let error = error as? ASWebAuthenticationSessionError, error.code == .canceledLogin { end = .closed }
            else { end = .failed }
            Task { @MainActor in deliver(end) }
        }
        let provider = WebAnchorProvider(anchor: signInAnchor())
        session.presentationContextProvider = provider
        session.prefersEphemeralWebBrowserSession = false
        self.session = session; anchor = provider
        guard session.start() else { self.session = nil; anchor = nil; return false }
        return true
    }

    /// Closes the sheet if it is up.
    func cancel() {
        generation += 1
        result = nil
        session?.cancel()
        session = nil; anchor = nil
    }
}

private final class WebAnchorProvider: NSObject {
    private let anchor: ASPresentationAnchor
    init(anchor: ASPresentationAnchor) { self.anchor = anchor }
}

extension WebAnchorProvider: ASWebAuthenticationPresentationContextProviding {
    nonisolated func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor { anchor }
}

// MARK: - Native Sign in with Apple (iOS only: macOS uses the browser flow and carries no Sign in with Apple entitlement)

#if os(iOS)
/// One `ASAuthorizationAppleIDRequest` (full name and email) with Core's hashed nonce.
@MainActor
final class AppleSignIn {
    /// Kept alive while the system sheet is up (the controller holds its delegate weakly).
    private var running: (controller: ASAuthorizationController, delegate: AppleSignInDelegate)?

    /// Throws ``CoreError/cancelled`` when the user closes the sheet.
    func authorize(hashedNonce: String) async throws -> AppleIDCredential {
        let request = ASAuthorizationAppleIDProvider().createRequest()
        request.requestedScopes = [.fullName, .email]
        request.nonce = hashedNonce
        let controller = ASAuthorizationController(authorizationRequests: [request])
        let delegate = AppleSignInDelegate(anchor: signInAnchor())
        controller.delegate = delegate
        controller.presentationContextProvider = delegate
        running = (controller, delegate)
        defer { running = nil }
        return try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<AppleIDCredential, Error>) in
            delegate.begin(continuation)
            controller.performRequests()
        }
    }
}

/// Turns the controller's callback (on whatever thread AuthenticationServices uses) into one resume of the waiting call.
private final class AppleSignInDelegate: NSObject {
    private let anchor: ASPresentationAnchor
    private let lock = NSLock()
    private var continuation: CheckedContinuation<AppleIDCredential, Error>?

    init(anchor: ASPresentationAnchor) { self.anchor = anchor }

    func begin(_ continuation: CheckedContinuation<AppleIDCredential, Error>) {
        lock.withLock { self.continuation = continuation }
    }

    func complete(_ result: Result<AppleIDCredential, Error>) {
        let waiting = lock.withLock { () -> CheckedContinuation<AppleIDCredential, Error>? in
            let current = self.continuation
            self.continuation = nil
            return current
        }
        waiting?.resume(with: result)
    }
}

extension AppleSignInDelegate: ASAuthorizationControllerDelegate, ASAuthorizationControllerPresentationContextProviding {
    nonisolated func presentationAnchor(for controller: ASAuthorizationController) -> ASPresentationAnchor { anchor }

    nonisolated func authorizationController(controller: ASAuthorizationController, didCompleteWithAuthorization authorization: ASAuthorization) {
        guard let credential = authorization.credential as? ASAuthorizationAppleIDCredential,
              let tokenData = credential.identityToken, let token = String(data: tokenData, encoding: .utf8), !token.isEmpty
        else { complete(.failure(CoreError(kind: .unsupported, message: "Apple 登录结果无效，请重试"))); return }
        complete(.success(AppleIDCredential(identityToken: token,
                                            authorizationCode: credential.authorizationCode.flatMap { String(data: $0, encoding: .utf8) },
                                            givenName: credential.fullName?.givenName,
                                            familyName: credential.fullName?.familyName)))
    }

    nonisolated func authorizationController(controller: ASAuthorizationController, didCompleteWithError error: any Error) {
        if let error = error as? ASAuthorizationError, error.code == .canceled { complete(.failure(CoreError.cancelled)); return }
        complete(.failure(CoreError(kind: .unsupported, message: "Apple 登录失败，请重试")))
    }
}

/// The system Sign in with Apple button (`ASAuthorizationAppleIDButton`, HIG): black on light, white on dark. Its tap runs
/// `action`, which first asks Core for the nonce; SwiftUI's `SignInWithAppleButton` would build the request before that.
struct AppleIDButton: View {
    let action: () -> Void
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        AppleIDButtonHost(style: scheme == .dark ? .white : .black, action: action).id(scheme)
    }
}

@MainActor
private final class AppleIDButtonTarget: NSObject {
    var action: () -> Void
    init(action: @escaping () -> Void) { self.action = action }
    @objc func tap() { action() }
}

private struct AppleIDButtonHost: UIViewRepresentable {
    let style: ASAuthorizationAppleIDButton.Style
    let action: () -> Void

    func makeCoordinator() -> AppleIDButtonTarget { AppleIDButtonTarget(action: action) }

    func makeUIView(context: Context) -> ASAuthorizationAppleIDButton {
        let button = ASAuthorizationAppleIDButton(authorizationButtonType: .signIn, authorizationButtonStyle: style)
        button.cornerRadius = 12
        button.addTarget(context.coordinator, action: #selector(AppleIDButtonTarget.tap), for: .touchUpInside)
        return button
    }

    func updateUIView(_ button: ASAuthorizationAppleIDButton, context: Context) { context.coordinator.action = action }
}
#endif

/// The key window, which presents the system sign-in sheets.
@MainActor
private func signInAnchor() -> ASPresentationAnchor {
    #if os(macOS)
    return NSApp.keyWindow ?? NSApp.mainWindow ?? NSApp.windows.first(where: { $0.isVisible }) ?? ASPresentationAnchor()
    #else
    let windows = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.flatMap(\.windows)
    return windows.first(where: { $0.isKeyWindow }) ?? windows.first ?? ASPresentationAnchor()
    #endif
}
