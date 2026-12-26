import SwiftUI
import AppKit
import NexClientKit

struct LoginView: View {
    @Environment(AppModel.self) private var model
    @State private var email = ""
    @State private var password = ""
    @State private var showPassword = false
    @State private var phone = ""
    @State private var code = ""
    @State private var mode: LoginMode?
    @FocusState private var focus: Field?
    private enum Field { case email, password, phone, code }

    private var currentMode: LoginMode? { LoginMode.current(mode, model.loginMethods) }

    private var privacyURL: URL { CoreOrigin.privacyPolicyURL(for: model.origin) }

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
        .onChange(of: currentMode) {
            showPassword = false
            focusFirstField()
        }
    }

    private var loginCard: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 12) {
                BrandMark(size: 40)
                Text("登录 NexBot").font(Theme.font(23, weight: .semibold))
            }

            if let choice = model.accountChoice {
                AccountChoiceView(model: model, choice: choice)
                    .padding(.top, 20)
                    .onAppear { password = ""; showPassword = false; code = ""; focus = nil }
            } else {
                if currentMode != nil { form }
                // Outside the form: its 取消 stays usable while a browser sign-in is pending.
                if model.loginMethods.hasExternalSignIn || model.isWaitingForBrowser {
                    ExternalSignIn(model: model).padding(.top, currentMode == nil ? 22 : 16)
                }
            }
            if case .loggedOut(let error?) = model.phase {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(Theme.font(12)).foregroundStyle(Theme.danger)
                    .textSelection(.enabled).padding(.top, 14)
                    .accessibilityIdentifier("login-error")
            }
            if model.hasSavedLogin, model.accountChoice == nil {
                Button("使用已保存的登录重新连接") { Task { await model.retryResume() } }
                    .buttonStyle(.link).font(Theme.font(12)).padding(.top, 10)
                    .disabled(model.isLoggingIn || model.isSendingCode)
            }
            if model.accountChoice == nil {
                HStack(spacing: 6) {
                    Text("没有账号？").foregroundStyle(Theme.muted)
                    Button("去注册") { NSWorkspace.shared.open(CoreOrigin.registerURL) }
                        .buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                }
                .font(Theme.font(13)).frame(maxWidth: .infinity).padding(.top, 14)
                .disabled(model.isLoggingIn || model.isSendingCode)
            }
        }
        .padding(34)
        .frame(width: 420)
        .cardSurface(RoundedRectangle(cornerRadius: ToneRadius.xl, style: .continuous))
    }

    private func field<C: View>(_ label: String, active: Bool, trailingPadding: CGFloat = 14, @ViewBuilder _ content: () -> C) -> some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        return VStack(alignment: .leading, spacing: 6) {
            Text(label).font(Theme.font(12, weight: .medium))
            content()
                .textFieldStyle(.plain).font(Theme.font(14)).autocorrectionDisabled()
                .padding(.leading, 14).padding(.trailing, trailingPadding).frame(height: 44)
                .background(Theme.card, in: shape)
                .overlay(
                    shape.strokeBorder(active ? Theme.brand : Theme.borderStrong, lineWidth: active ? 1.2 : 1)
                        .allowsHitTesting(false)
                )
                .overlay(
                    shape.stroke(active ? Theme.brandRing.opacity(0.55) : .clear, lineWidth: 3)
                        .allowsHitTesting(false)
                )
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: 16) {
            if model.loginMethods.password && model.loginMethods.sms {
                Picker("登录方式", selection: Binding(get: { currentMode ?? .password }, set: { mode = $0 })) {
                    Text("邮箱").tag(LoginMode.password)
                    Text("手机号").tag(LoginMode.phone)
                }
                .pickerStyle(.segmented).labelsHidden()
            }
            switch currentMode {
            case .password?: passwordFields
            case .phone?: phoneFields
            case nil: EmptyView()
            }
        }
        .padding(.top, 22)
        .disabled(model.isLoggingIn || model.isSendingCode)
        .onAppear { focusFirstField() }
    }

    private func focusFirstField() {
        switch currentMode {
        case .phone?:
            if phone.isEmpty { focus = .phone }
        case .password?:
            if email.isEmpty { focus = .email }
        case nil:
            focus = nil
        }
    }

    // MARK: 邮箱 + 密码

    @ViewBuilder private var passwordFields: some View {
        field("邮箱", active: focus == .email) {
            TextField("", text: $email, prompt: Text("输入邮箱地址").foregroundStyle(Theme.muted.opacity(0.7)))
                .textContentType(.username)
                .focused($focus, equals: .email)
                .onSubmit { focus = .password }
                .accessibilityLabel("邮箱")
        }
        field("密码", active: focus == .password, trailingPadding: 8) {
            HStack(spacing: 6) {
                Group {
                    let prompt = Text("输入密码").foregroundStyle(Theme.muted.opacity(0.7))
                    if showPassword {
                        TextField("", text: $password, prompt: prompt)
                    } else {
                        SecureField("", text: $password, prompt: prompt)
                    }
                }
                .textContentType(.password)
                .focused($focus, equals: .password)
                .onSubmit(submit)
                .accessibilityLabel("密码")
                Button { togglePasswordVisibility() } label: {
                    Image(systemName: showPassword ? "eye.slash" : "eye")
                        .font(.system(size: 14))
                        .foregroundStyle(Theme.muted)
                        .frame(width: 28, height: 28)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help(showPassword ? "隐藏密码" : "显示密码")
                .accessibilityLabel(showPassword ? "隐藏密码" : "显示密码")
            }
        }
        loginButton(enabled: canSubmit, action: submit)
    }

    private var canSubmit: Bool {
        !model.isLoggingIn && !email.trimmingCharacters(in: .whitespaces).isEmpty && !password.isEmpty
    }

    private func togglePasswordVisibility() {
        let wasFocused = focus == .password
        showPassword.toggle()
        if wasFocused {
            Task { focus = .password }
        }
    }

    private func submit() {
        let account = email, secret = password
        password = ""  // cleared after every attempt
        showPassword = false
        guard !account.trimmingCharacters(in: .whitespaces).isEmpty, !secret.isEmpty else { return }
        Task { await model.login(account: account, password: secret) }
    }

    // MARK: 手机号

    @ViewBuilder private var phoneFields: some View {
        field("手机号", active: focus == .phone) {
            HStack(spacing: 10) {
                Text("+86")
                    .font(Theme.font(14, weight: .medium))
                    .monospacedDigit()
                    .foregroundStyle(Theme.foreground)
                    .fixedSize()
                Rectangle()
                    .fill(Theme.borderStrong)
                    .frame(width: 1, height: 17)
                    .accessibilityHidden(true)
                TextField("", text: $phone, prompt: Text("输入手机号").foregroundStyle(Theme.muted.opacity(0.7)))
                    .focused($focus, equals: .phone)
                    .onSubmit(sendCode)
                    .accessibilityLabel("手机号")
            }
        }
        field("短信验证码", active: focus == .code) {
            HStack(spacing: 10) {
                TextField("", text: $code, prompt: Text("输入 6 位验证码").foregroundStyle(Theme.muted.opacity(0.7)))
                    .textContentType(.oneTimeCode)
                    .onChange(of: code) { _, value in code = AppModel.smsCodeInput(value) }
                    .focused($focus, equals: .code)
                    .onSubmit(verify)
                    .accessibilityLabel("短信验证码")
                Rectangle()
                    .fill(Theme.borderStrong)
                    .frame(width: 1, height: 17)
                    .accessibilityHidden(true)
                SMSCodeButton(model: model, phone: phone, action: sendCode)
            }
        }
        loginButton(enabled: canVerify, action: verify)
    }

    private var canVerify: Bool {
        !model.isLoggingIn && !model.isSendingCode && AppModel.isValidSMSCode(code)
            && model.smsLogin?.phone == phone.trimmingCharacters(in: .whitespaces)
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
            .foregroundStyle(Theme.primaryForeground).frame(maxWidth: .infinity).frame(height: 44)
            .background(Theme.primary.opacity(enabled ? 1 : 0.45), in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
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
