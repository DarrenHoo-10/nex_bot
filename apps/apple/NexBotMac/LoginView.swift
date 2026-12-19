import SwiftUI
import AppKit
import NexClientKit

struct LoginView: View {
    @Environment(AppModel.self) private var model
    @State private var email = ""
    @State private var password = ""
    @State private var phone = ""
    @State private var code = ""
    @State private var mode: LoginMode?
    @FocusState private var focus: Field?
    private enum Field { case email, password, phone, code }

    private var currentMode: LoginMode { LoginMode.current(mode, model.loginMethods) }

    private var privacyURL: URL {
        let base = (try? CoreOrigin(model.origin.trimmingCharacters(in: .whitespacesAndNewlines)).string) ?? CoreOrigin.defaultString
        return URL(string: "\(base)/privacy.html") ?? URL(string: "\(CoreOrigin.defaultString)/privacy.html")!
    }

    var body: some View {
        ZStack {
            WorkspaceSurface(kind: .login)
            ScrollView {
                VStack(spacing: 12) {
                    loginCard
                    Link("隐私政策", destination: privacyURL)
                        .font(Theme.font(12))
                        .foregroundStyle(Theme.muted)
                }
                .frame(maxWidth: .infinity).padding(.vertical, 30)
            }
            .defaultScrollAnchor(.center)
        }
        .task { await debugAutoLogin() }
        .task(id: model.origin) {
            model.cancelSMSLogin()
            await model.loadLoginMethods()
        }
    }

    private var loginCard: some View {
        VStack(alignment: .leading, spacing: 0) {
            BrandMark(size: 56)
            Text("登录 NexBot").font(Theme.font(26, weight: .semibold)).padding(.top, 26)

            if model.phase == .resuming {
                resuming
            } else if let choice = model.accountChoice {
                AccountChoiceView(model: model, choice: choice)
                    .padding(.top, 20)
                    .onAppear { password = ""; code = ""; focus = nil }
            } else {
                form
                // Outside the form: its 取消 stays usable while a browser sign-in is pending.
                if model.loginMethods.google || model.loginMethods.apple { ExternalSignIn(model: model).padding(.top, 16) }
            }
            if case .loggedOut(let error?) = model.phase {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(Theme.font(12)).foregroundStyle(Theme.danger)
                    .textSelection(.enabled).padding(.top, 14)
                    .accessibilityIdentifier("login-error")
            }
            if model.phase != .resuming, model.hasSavedLogin, model.accountChoice == nil {
                Button("使用已保存的登录重新连接") { Task { await model.retryResume() } }
                    .buttonStyle(.link).font(Theme.font(12)).padding(.top, 10)
                    .disabled(model.isLoggingIn || model.isSendingCode)
            }
        }
        .padding(36)
        .frame(width: 420)
        .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.xl, style: .continuous))
    }

    private var resuming: some View {
        VStack(spacing: 14) {
            ProgressView().controlSize(.regular)
            Text("正在恢复登录…").font(Theme.font(13)).foregroundStyle(Theme.muted)
            Button("改用其他账号登录") { Task { await model.switchAccount() } }
                .buttonStyle(.link).font(Theme.font(12))
        }
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .contain)
        .padding(.top, 26).padding(.bottom, 6)
    }

    private func field<C: View>(_ label: String, active: Bool, @ViewBuilder _ content: () -> C) -> some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return VStack(alignment: .leading, spacing: 8) {
            Text(label).font(Theme.font(12, weight: .medium))
            content()
                .textFieldStyle(.plain).font(Theme.font(14)).autocorrectionDisabled()
                .padding(.horizontal, 14).frame(height: 44)
                .background(Theme.card, in: shape)
                .overlay(shape.strokeBorder(Theme.borderStrong, lineWidth: 1))
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: 16) {
            if model.loginMethods.sms && model.loginMethods.password {
                Picker("登录方式", selection: Binding(get: { currentMode }, set: { mode = $0 })) {
                    Text("手机号").tag(LoginMode.phone)
                    Text("邮箱").tag(LoginMode.password)
                }
                .pickerStyle(.segmented).labelsHidden()
            }
            if currentMode == .phone { phoneFields } else { passwordFields }
        }
        .padding(.top, 28)
        .disabled(model.isLoggingIn || model.isSendingCode)
        .onAppear { focusFirstField() }
        .onChange(of: currentMode) { focusFirstField() }
    }

    private func focusFirstField() {
        if currentMode == .phone { if phone.isEmpty { focus = .phone } } else if email.isEmpty { focus = .email }
    }

    // MARK: 邮箱 + 密码

    @ViewBuilder private var passwordFields: some View {
        field("邮箱", active: focus == .email) {
            TextField("", text: $email, prompt: Text("输入你的邮箱").foregroundStyle(Theme.muted.opacity(0.7)))
                .textContentType(.username)
                .focused($focus, equals: .email)
                .onSubmit { focus = .password }
        }
        field("密码", active: focus == .password) {
            SecureField("", text: $password, prompt: Text("输入密码").foregroundStyle(Theme.muted.opacity(0.7)))
                .textContentType(.password)
                .focused($focus, equals: .password)
                .onSubmit(submit)
        }
        loginButton(enabled: canSubmit, action: submit)

        HStack(spacing: 6) {
            Text("没有账号？").foregroundStyle(Theme.muted)
            Button("去注册") { NSWorkspace.shared.open(URL(string: "https://user.nexorai.com.cn/register/nexbot")!) }
                .buttonStyle(.plain).foregroundStyle(Theme.brand)
        }
        .font(Theme.font(13)).frame(maxWidth: .infinity).padding(.top, 8)
    }

    private var canSubmit: Bool {
        !model.isLoggingIn && !email.trimmingCharacters(in: .whitespaces).isEmpty && !password.isEmpty
    }

    private func submit() {
        let account = email, secret = password
        password = ""  // cleared after every attempt
        guard !account.trimmingCharacters(in: .whitespaces).isEmpty, !secret.isEmpty else { return }
        Task { await model.login(account: account, password: secret) }
    }

    // MARK: 手机号

    @ViewBuilder private var phoneFields: some View {
        field("手机号", active: focus == .phone) {
            TextField("", text: $phone, prompt: Text("输入手机号").foregroundStyle(Theme.muted.opacity(0.7)))
                .focused($focus, equals: .phone)
                .onSubmit(sendCode)
        }
        field("验证码", active: focus == .code) {
            HStack(spacing: 10) {
                TextField("", text: $code, prompt: Text("输入验证码").foregroundStyle(Theme.muted.opacity(0.7)))
                    .textContentType(.oneTimeCode)
                    .focused($focus, equals: .code)
                    .onSubmit(verify)
                SMSCodeButton(model: model, phone: phone, action: sendCode)
            }
        }
        loginButton(enabled: canVerify, action: verify)
        if model.loginMethods.password {
            Button("已有邮箱账号？用邮箱登录") { mode = .password; focus = .email }
                .buttonStyle(.link).font(Theme.font(13)).frame(maxWidth: .infinity)
        }
    }

    /// The code was sent to the number in the field, and one was typed.
    private var canVerify: Bool {
        !model.isLoggingIn && model.smsLogin?.phone == phone.trimmingCharacters(in: .whitespaces) && !code.trimmingCharacters(in: .whitespaces).isEmpty
    }

    private func sendCode() {
        let number = phone
        guard !number.trimmingCharacters(in: .whitespaces).isEmpty, !model.isSendingCode else { return }
        if let sent = model.smsLogin, sent.phone == number.trimmingCharacters(in: .whitespaces), sent.resendWait() > 0 { return }
        Task {
            if await model.sendSMSCode(phone: number) { code = ""; focus = .code }
        }
    }

    private func verify() {
        guard canVerify else { return }
        let entered = code
        Task { await model.verifySMSCode(entered) }
    }

    // MARK: Pieces

    private func loginButton(enabled: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                if self.model.isLoggingIn { ProgressView().controlSize(.small) }
                Text(self.model.isLoggingIn ? "正在登录…" : "登录").font(Theme.font(14, weight: .semibold))
            }
            .foregroundStyle(Theme.onInk).frame(maxWidth: .infinity).frame(height: 44)
            .background(Theme.ink.opacity(enabled ? 1 : 0.45), in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            .shadow(color: enabled ? Theme.shadowInk.opacity(0.14) : .clear, radius: 10, y: 4)
            .contentShape(Rectangle())
        }
        .plainActionFeedback()
        .keyboardShortcut(.defaultAction)
        .disabled(!enabled)
    }

    /// DEBUG-only: NEXBOT_FIXTURE_AUTOLOGIN_ACCOUNT / _PASSWORD submit the form once per launch so fixture runs can be scripted.
    private func debugAutoLogin() async {
        #if DEBUG
        let env = ProcessInfo.processInfo.environment
        guard !DebugHooks.autoLoginUsed, let account = env["NEXBOT_FIXTURE_AUTOLOGIN_ACCOUNT"], let secret = env["NEXBOT_FIXTURE_AUTOLOGIN_PASSWORD"] else { return }
        DebugHooks.autoLoginUsed = true
        while model.phase == .launching || model.phase == .resuming { try? await Task.sleep(for: .milliseconds(100)) }
        guard case .loggedOut = model.phase else { return }
        mode = .password
        email = account
        await model.login(account: account, password: secret)
        #endif
    }
}

#if DEBUG
@MainActor enum DebugHooks { static var autoLoginUsed = false }
#endif
