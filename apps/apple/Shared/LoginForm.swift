import SwiftUI
import NexClientKit

/// Both platforms keep the same form alive when switching methods. Email registration
/// has its own draft, while phone, Apple and Google use the normal verified identity flow.
struct LoginForm: View {
    let model: AppModel
    var originError: String? = nil
    @State private var email = ""
    @State private var password = ""
    @State private var showPassword = false
    @State private var phone = ""
    @State private var smsCode = ""
    @State private var mode: LoginMode?
    @State private var registered = false
    @FocusState private var focus: Field?
    private enum Field { case name, email, invite, password, phone, code }

    private var registering: Bool { model.registration != nil }
    private var currentMode: LoginMode? { LoginMode.current(mode, model.loginMethods) }
    private var busy: Bool { model.isLoggingIn || model.isSendingCode || model.isRegisteringEmail }
    private var number: String { phone.trimmingCharacters(in: .whitespaces) }
    private var sentSMS: SMSLogin? { model.smsLogin.flatMap { $0.phone == number ? $0 : nil } }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            if !registered {
                HStack(spacing: 12) {
                    #if os(macOS)
                    BrandMark(size: 40)
                    Text(registering ? "注册 NexBot" : "登录 NexBot").font(Theme.font(23, weight: .semibold))
                    #else
                    BrandMark(size: 42)
                    Text(registering ? "注册 NexBot" : "登录 NexBot").font(.title2.weight(.semibold))
                    #endif
                }
            }
            if let choice = model.accountChoice {
                AccountChoiceView(model: model, choice: choice)
                    .onAppear { clearSecrets() }
            } else if registered {
                registrationComplete
            } else {
                if model.loginMethods.password && model.loginMethods.sms {
                    Picker(registering ? "注册方式" : "登录方式", selection: Binding(
                        get: { currentMode ?? .password },
                        set: { mode = $0; model.clearLoginError() }
                    )) {
                        Text("邮箱").tag(LoginMode.password)
                        Text("手机号").tag(LoginMode.phone)
                    }
                    .pickerStyle(.segmented).labelsHidden()
                    .disabled(busy)
                }
                Group {
                    switch currentMode {
                    case .password?:
                        if let draft = model.registration {
                            registrationFields(draft)
                        } else {
                            loginFields
                        }
                    case .phone?: phoneFields
                    case nil: EmptyView()
                    }
                }
                .disabled(busy)
                if let errorText {
                    Text(errorText).foregroundStyle(Theme.danger).font(.callout)
                        .accessibilityIdentifier("login-error")
                }
                if let originError { Text(originError).foregroundStyle(Theme.danger).font(.footnote) }
                if model.loginMethods.hasExternalSignIn || model.isWaitingForBrowser {
                    ExternalSignIn(model: model)
                }
                if model.hasSavedLogin && !registering { savedLogin.disabled(busy) }
                HStack(spacing: 6) {
                    Text(registering ? "已有账号？" : "没有账号？").foregroundStyle(Theme.muted)
                    Button(registering ? "直接登录" : "去注册", action: switchPage)
                        .buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                }
                .font(.footnote).frame(maxWidth: .infinity)
                .disabled(model.isLoggingIn || model.isSendingCode)
            }
        }
        .task(id: model.origin) {
            model.cancelSMSLogin()
            await model.loadLoginMethods()
        }
        .onAppear { focusFirstField() }
        .onChange(of: currentMode) {
            showPassword = false
            if !registered { focusFirstField() }
        }
        .onChange(of: model.origin) {
            clearSecrets()
            email = ""; mode = nil; registered = false
        }
        .onChange(of: model.isLoggingIn) { if model.isLoggingIn { showPassword = false } }
        .onDisappear { model.cancelRegistration(); clearSecrets() }
        #if DEBUG
        .task { if let used = await DebugHooks.autoLogin(model) { mode = .password; email = used } }
        #endif
    }

    private var errorText: String? {
        if case .loggedOut(let error?) = model.phase { return error }
        return currentMode == .password ? model.registration?.error : nil
    }

    private var savedLogin: some View {
        #if os(macOS)
        Button("使用已保存的登录重新连接") { Task { await model.retryResume() } }
            .buttonStyle(.link).font(Theme.font(12))
        #else
        HStack(spacing: 12) {
            Button("重新连接") { Task { await model.retryResume() } }.buttonStyle(PillButtonStyle())
            Button("改用其他账号登录") { Task { await model.switchAccount() } }.buttonStyle(PillButtonStyle(danger: true))
        }
        #endif
    }

    private func clearSecrets() {
        password = ""; showPassword = false; phone = ""; smsCode = ""; focus = nil
    }

    private func switchPage() {
        clearSecrets()
        mode = .password
        if registering { model.cancelRegistration() } else { model.beginRegistration() }
        focusFirstField()
    }

    private func focusFirstField() {
        focus = nil
        #if os(macOS)
        switch currentMode {
        case .phone?: if phone.isEmpty { focus = .phone }
        case .password?: focus = registering ? .name : (email.isEmpty ? .email : .password)
        case nil: break
        }
        #endif
    }

    // MARK: Email

    private var registrationComplete: some View {
        VStack(spacing: 14) {
            BrandMark(size: 60)
                .overlay(alignment: .bottomTrailing) {
                    Image(systemName: "checkmark.circle.fill")
                        .font(.system(size: 22)).foregroundStyle(Theme.brand)
                        .background(Theme.card, in: Circle()).accessibilityHidden(true)
                }
            Text("注册成功").font(.title2.weight(.semibold))
            Text("现在可以用邮箱和密码登录 NexBot 了。")
                .font(.callout).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
            primaryButton("返回 NexBot 登录") {
                registered = false
                focusFirstField()
            }
            .padding(.top, 14)
        }
        .frame(maxWidth: .infinity)
    }

    @ViewBuilder private var loginFields: some View {
        emailField($email)
        passwordField($password, submit: login)
        primaryButton(model.isLoggingIn ? "正在登录…" : "登录",
                      enabled: !email.trimmingCharacters(in: .whitespaces).isEmpty && !password.isEmpty,
                      action: login)
    }

    private func login() {
        let account = email, secret = password
        guard !registering, !busy, !account.trimmingCharacters(in: .whitespaces).isEmpty, !secret.isEmpty else { return }
        password = ""; showPassword = false; focus = nil
        Task { await model.login(account: account, password: secret) }
    }

    @ViewBuilder private func registrationFields(_ registration: EmailRegistration) -> some View {
        @Bindable var draft = registration
        field("昵称", .name) {
            TextField("怎么称呼你", text: $draft.displayName)
                .focused($focus, equals: .name).submitLabel(.next)
                .onSubmit { focus = .email }
        }
        emailField($draft.email)
        if draft.requiresInvite {
            field("邀请码", .invite) {
                TextField("输入邀请码", text: $draft.invite)
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    #endif
                    .focused($focus, equals: .invite).submitLabel(.next)
                    .onSubmit { focus = .code }
            }
        }
        codeField("邮箱验证码", text: $draft.code, submit: { focus = .password }) {
            VerificationCodeButton(resendAt: draft.resendAt, sending: draft.pending == .sendCode,
                                   canSend: !busy && !draft.email.isEmpty) { register(.sendCode) }
        }
        .onChange(of: draft.resendAt) { if draft.resendAt != nil { focus = .code } }
        .onChange(of: draft.requiresInvite) { if draft.requiresInvite { focus = .invite } }
        passwordField($draft.password) { register(.createAccount) }
        primaryButton(draft.pending == .createAccount ? "正在创建…" : "创建账号") { register(.createAccount) }
    }

    private func register(_ action: EmailRegistration.Action) {
        guard !busy else { return }
        focus = nil; showPassword = false
        model.performRegistration(action) { address in
            clearSecrets()
            email = address
            mode = .password
            registered = true
        }
    }

    private func emailField(_ text: Binding<String>) -> some View {
        field("邮箱", .email) {
            TextField("输入邮箱地址", text: text)
                .textContentType(.username)
                #if os(iOS)
                .keyboardType(.emailAddress).textInputAutocapitalization(.never)
                #endif
                .focused($focus, equals: .email).submitLabel(.next)
                .onSubmit { focus = registering ? (model.registration?.requiresInvite == true ? .invite : .code) : .password }
                .accessibilityLabel("邮箱")
        }
    }

    private func passwordField(_ text: Binding<String>, submit: @escaping () -> Void) -> some View {
        field("密码", .password, trailingPadding: 4) {
            HStack(spacing: 4) {
                Group {
                    let prompt = registering ? "至少 8 个字符" : "输入密码"
                    if showPassword { TextField(prompt, text: text) }
                    else { SecureField(prompt, text: text) }
                }
                .textContentType(registering ? .newPassword : .password)
                #if os(iOS)
                .textInputAutocapitalization(.never)
                #endif
                .focused($focus, equals: .password).submitLabel(.go)
                .onSubmit(submit).accessibilityLabel("密码")
                Button {
                    let wasFocused = focus == .password
                    showPassword.toggle()
                    if wasFocused { Task { focus = .password } }
                } label: {
                    Image(systemName: showPassword ? "eye.slash" : "eye")
                        .foregroundStyle(Theme.muted)
                        .frame(width: 36, height: 44).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(showPassword ? "隐藏密码" : "显示密码")
            }
        }
    }

    // MARK: Phone

    @ViewBuilder private var phoneFields: some View {
        field("手机号", .phone) {
            HStack(spacing: 10) {
                Text("+86").fontWeight(.medium).monospacedDigit().fixedSize()
                separator
                TextField("输入手机号", text: $phone)
                    #if os(iOS)
                    .textContentType(.telephoneNumber).keyboardType(.phonePad)
                    #endif
                    .focused($focus, equals: .phone)
                    .onSubmit(sendSMS)
                    .accessibilityLabel("手机号")
            }
        }
        codeField("短信验证码", text: $smsCode, submit: verify) {
            VerificationCodeButton(resendAt: sentSMS?.resendAt, sending: model.isSendingCode,
                                   canSend: !busy && !number.isEmpty, action: sendSMS)
        }
        primaryButton(model.isLoggingIn ? "正在登录…" : (registering ? "继续" : "登录"),
                      enabled: canVerify, action: verify)
    }

    private var canVerify: Bool { sentSMS != nil && AppModel.isValidSMSCode(smsCode) }

    private func sendSMS() {
        let target = number
        guard !target.isEmpty, !busy, (sentSMS?.resendWait() ?? 0) == 0 else { return }
        focus = nil
        Task {
            if await model.sendSMSCode(phone: target), number == target {
                smsCode = ""; focus = .code
            }
        }
    }

    private func verify() {
        guard canVerify, !busy else { return }
        focus = nil
        let entered = smsCode
        Task { await model.verifySMSCode(entered) }
    }

    // MARK: Shared controls

    private var separator: some View {
        Rectangle().fill(Theme.borderStrong).frame(width: 1, height: 17).accessibilityHidden(true)
    }

    private func codeField<ButtonContent: View>(_ label: String, text: Binding<String>,
                                                submit: @escaping () -> Void,
                                                @ViewBuilder button: () -> ButtonContent) -> some View {
        field(label, .code) {
            HStack(spacing: 10) {
                TextField("输入 6 位验证码", text: Binding(get: { text.wrappedValue },
                                                       set: { text.wrappedValue = AppModel.smsCodeInput($0) }))
                    .textContentType(.oneTimeCode)
                    #if os(iOS)
                    .keyboardType(.numberPad)
                    #endif
                    .focused($focus, equals: .code)
                    .onSubmit(submit).accessibilityLabel(label)
                separator
                button()
            }
        }
    }

    private func primaryButton(_ title: String, enabled: Bool = true, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                #if os(macOS)
                if model.isLoggingIn { ProgressView().controlSize(.small) }
                Text(title).font(Theme.font(14, weight: .semibold))
                #else
                Text(title).font(.body.weight(.semibold))
                #endif
            }
            .foregroundStyle(Theme.primaryForeground).frame(maxWidth: .infinity).frame(height: 46)
            .background(Theme.primary, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            .contentShape(Rectangle())
        }
        #if os(macOS)
        .plainActionFeedback()
        .keyboardShortcut(.defaultAction)
        #else
        .iosTonePress(.button)
        #endif
        .disabled(!enabled || busy).opacity(enabled && !busy ? 1 : 0.45)
    }

    private func field<Content: View>(_ label: String, _ id: Field, trailingPadding: CGFloat = 12,
                                      @ViewBuilder content: () -> Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let active = focus == id
        return VStack(alignment: .leading, spacing: 6) {
            #if os(macOS)
            Text(label).font(Theme.font(12, weight: .medium))
            #else
            Text(label).font(.footnote.weight(.semibold))
            #endif
            content()
                .autocorrectionDisabled()
                #if os(macOS)
                .textFieldStyle(.plain).font(Theme.font(14))
                .padding(.leading, 14).padding(.trailing, trailingPadding).frame(height: 44)
                .background(Theme.card, in: shape)
                .overlay(shape.stroke(active ? Theme.brandRing.opacity(0.55) : .clear, lineWidth: 3).allowsHitTesting(false))
                #else
                .padding(.leading, 12).padding(.trailing, trailingPadding).frame(height: 44)
                .background(active ? Theme.card : Theme.inset, in: shape)
                #endif
                .overlay(shape.strokeBorder(active ? Theme.brand : Theme.borderStrong, lineWidth: active ? 1 : 0.75)
                    .allowsHitTesting(false))
        }
    }
}
