import SwiftUI
import NexClientKit

/// Unified login and registration card shared by macOS and iOS (`docs/design/auth-flow-prototype.html`).
/// Step 1: unified entry with method dropdown -> Step 2a (password) / Step 2b (create account) /
/// OAuth wait (replaces whole card) / Step 2c (new identity) -> Step 3 (bind email).
struct LoginForm: View {
    let model: AppModel
    var originError: String? = nil

    @State private var email = ""
    @State private var password = ""
    @State private var showPassword = false
    @State private var showPasswordConfirm = false
    @State private var phone = ""
    @State private var smsCode = ""
    @State private var mode: LoginMode?
    @State private var browser = BrowserSignIn()
    #if os(iOS)
    @State private var apple = AppleSignIn()
    #endif
    @FocusState private var focus: Field?

    private enum Field { case email, password, passwordConfirm, phone, code }

    private var currentMode: LoginMode { LoginMode.current(mode, model.loginMethods) }
    private var busy: Bool {
        model.isLoggingIn || model.isSendingCode || model.isContinuingEmail || model.isRegisteringEmail
    }
    private var number: String { phone.trimmingCharacters(in: .whitespaces) }
    private var sentSMS: SMSLogin? { model.smsLogin.flatMap { $0.phone == number ? $0 : nil } }
    private var canVerifySMS: Bool { sentSMS != nil && AppModel.isValidSMSCode(smsCode) }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            if let provider = model.waitingBrowserProvider {
                BrowserAuthWaitingView(provider: provider, onCancel: cancelBrowser)
            } else if let choice = model.accountChoice {
                AccountChoiceView(model: model, choice: choice)
                    .onAppear { clearSecrets() }
            } else if let loginEmail = model.emailLoginAddress {
                emailLoginStep(loginEmail)
            } else if let draft = model.registration {
                emailRegisterStep(draft)
            } else {
                entryStep
            }
        }
        .task(id: model.origin) {
            model.cancelSMSLogin()
            await model.loadLoginMethods()
        }
        .onAppear { focusEntryField() }
        .onChange(of: currentMode) {
            showPassword = false
            showPasswordConfirm = false
            if model.emailLoginAddress == nil && model.registration == nil && model.accountChoice == nil {
                focusEntryField()
            }
        }
        .onChange(of: model.origin) {
            clearSecrets()
            email = ""
            mode = nil
        }
        .onChange(of: model.isLoggingIn) {
            if model.isLoggingIn {
                showPassword = false
                showPasswordConfirm = false
            }
        }
        .onDisappear {
            model.cancelRegistration()
            clearSecrets()
        }
        #if DEBUG
        .task {
            if let used = await DebugHooks.autoLogin(model) {
                mode = .email
                email = used
            }
        }
        #endif
    }

    private var phaseErrorText: String? {
        if case .loggedOut(let error?) = model.phase, !error.isEmpty { return error }
        return nil
    }

    private var registrationErrorText: String? {
        if let draftError = model.registration?.error, !draftError.isEmpty { return draftError }
        return phaseErrorText
    }

    // MARK: - Step 1: Unified entry

    @ViewBuilder
    private var entryStep: some View {
        HStack(spacing: 11) {
            #if os(macOS)
            BrandMark(size: 38)
            Text("登录或注册 NexBot").font(Theme.font(21, weight: .semibold))
            #else
            BrandMark(size: 40)
            Text("登录或注册 NexBot").font(.title2.weight(.semibold))
            #endif
        }

        VStack(alignment: .leading, spacing: 14) {
            if model.loginMethods.showsMethodSelector {
                LoginMethodSelector(
                    options: model.loginMethods.availableMethods,
                    selection: Binding(
                        get: { currentMode },
                        set: { next in
                            mode = next
                            model.clearLoginError()
                        }
                    ),
                    disabled: busy
                )
            }

            switch currentMode {
            case .email:
                emailEntryBody
            case .phone:
                phoneEntryBody
            case .google:
                if let error = phaseErrorText { AuthErrorBanner(text: error) }
                if let originError { AuthErrorBanner(text: originError) }
                GoogleSignInButton(disabled: busy) { signInWithBrowser("google") }
            case .apple:
                if let error = phaseErrorText { AuthErrorBanner(text: error) }
                if let originError { AuthErrorBanner(text: originError) }
                #if os(iOS)
                AppleSignInButtonView(disabled: busy, action: signInWithApple)
                #else
                AppleSignInButtonView(disabled: busy) { signInWithBrowser("apple") }
                #endif
            }

            if model.hasSavedLogin {
                savedLogin.disabled(busy)
            }
        }

        AuthLegalFooter(origin: model.origin)
    }

    @ViewBuilder
    private var emailEntryBody: some View {
        AuthFieldContainer(label: "邮箱", active: focus == .email, isError: phaseErrorText != nil) {
            TextField("输入邮箱地址", text: $email)
                .textContentType(.username)
                #if os(iOS)
                .keyboardType(.emailAddress)
                .textInputAutocapitalization(.never)
                #endif
                .focused($focus, equals: .email)
                .submitLabel(.continue)
                .onSubmit(submitEmailContinue)
                .accessibilityLabel("邮箱")
        }
        .disabled(busy)
        .onChange(of: email) {
            if model.emailLoginAddress == nil && model.registration == nil {
                model.clearLoginError()
            }
        }

        if let error = phaseErrorText { AuthErrorBanner(text: error) }
        if let originError { AuthErrorBanner(text: originError) }

        AuthPrimaryButton(
            title: model.isContinuingEmail ? "正在继续…" : "继续",
            loading: model.isContinuingEmail,
            enabled: !email.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !busy,
            isDefaultAction: true,
            action: submitEmailContinue
        )
    }

    @ViewBuilder
    private var phoneEntryBody: some View {
        AuthFieldContainer(label: "手机号", active: focus == .phone) {
            HStack(spacing: 10) {
                Text("+86").fontWeight(.medium).monospacedDigit().fixedSize()
                separator
                TextField("输入 11 位手机号", text: $phone)
                    #if os(iOS)
                    .textContentType(.telephoneNumber)
                    .keyboardType(.phonePad)
                    #endif
                    .focused($focus, equals: .phone)
                    .onSubmit(sendSMS)
                    .accessibilityLabel("手机号")
            }
        }
        .disabled(busy)
        .onChange(of: phone) { model.clearLoginError() }

        VStack(alignment: .leading, spacing: 6) {
            codeField("短信验证码", text: $smsCode, submit: verifySMS) {
                VerificationCodeButton(
                    resendAt: sentSMS?.resendAt,
                    sending: model.isSendingCode,
                    canSend: !busy && !number.isEmpty,
                    action: sendSMS
                )
            }
            .disabled(busy)
            .onChange(of: smsCode) { model.clearLoginError() }

            if sentSMS != nil {
                Text("已发送验证码")
                    .font(Self.hintFont)
                    .foregroundStyle(Theme.muted)
            }
        }

        if let error = phaseErrorText { AuthErrorBanner(text: error) }
        if let originError { AuthErrorBanner(text: originError) }

        AuthPrimaryButton(
            title: model.isLoggingIn ? "正在继续…" : "继续",
            loading: model.isLoggingIn,
            enabled: canVerifySMS && !busy,
            isDefaultAction: true,
            action: verifySMS
        )
    }

    // MARK: - Step 2a: Email password login

    @ViewBuilder
    private func emailLoginStep(_ loginEmail: String) -> some View {
        AuthBackButton(disabled: busy, action: backFromEmailStep)

        Text("输入密码")
            .font(Self.stepTitleFont)
            .foregroundStyle(Theme.foreground)

        AuthIdentityPill(mode: .email, text: loginEmail)

        VStack(alignment: .leading, spacing: 14) {
            passwordField(
                label: "密码",
                prompt: "输入密码",
                text: $password,
                showText: $showPassword,
                fieldID: .password,
                isNewPassword: false,
                isError: phaseErrorText != nil,
                submitLabel: .go
            ) {
                submitPasswordLogin(loginEmail)
            }
            .disabled(busy)
            .onChange(of: password) {
                if !password.isEmpty, phaseErrorText != "账号已创建，请输入密码登录" {
                    model.clearLoginError()
                }
            }

            if let error = phaseErrorText { AuthErrorBanner(text: error) }

            AuthPrimaryButton(
                title: model.isLoggingIn ? "正在登录…" : "登录",
                loading: model.isLoggingIn,
                enabled: !password.isEmpty && !busy,
                isDefaultAction: true
            ) {
                submitPasswordLogin(loginEmail)
            }
        }
        .onAppear {
            email = loginEmail
            password = ""
            showPassword = false
            focus = .password
        }
    }

    // MARK: - Step 2b: Email create account

    @ViewBuilder
    private func emailRegisterStep(_ registration: EmailRegistration) -> some View {
        @Bindable var draft = registration

        AuthBackButton(disabled: busy, action: backFromEmailStep)

        Text("创建账号")
            .font(Self.stepTitleFont)
            .foregroundStyle(Theme.foreground)

        AuthIdentityPill(mode: .email, text: draft.email)

        VStack(alignment: .leading, spacing: 14) {
            VStack(alignment: .leading, spacing: 6) {
                codeField("邮箱验证码", text: $draft.code, submit: { focus = .password }) {
                    VerificationCodeButton(
                        resendAt: draft.resendAt,
                        sending: draft.pending == .sendCode,
                        canSend: !busy,
                        action: { performRegister(.sendCode) }
                    )
                }
                .disabled(busy)
                .onChange(of: draft.code) {
                    if !draft.code.isEmpty { draft.clearError() }
                }

                Text("验证码已发送，10 分钟内有效")
                    .font(Self.hintFont)
                    .foregroundStyle(Theme.muted)
            }

            passwordField(
                label: "设置密码",
                prompt: "至少 8 个字符",
                text: $draft.password,
                showText: $showPassword,
                fieldID: .password,
                isNewPassword: true,
                isError: false,
                submitLabel: .next
            ) {
                focus = .passwordConfirm
            }
            .disabled(busy)
            .onChange(of: draft.password) {
                if !draft.password.isEmpty { draft.clearError() }
            }

            passwordField(
                label: "确认密码",
                prompt: "再次输入密码",
                text: $draft.passwordConfirm,
                showText: $showPasswordConfirm,
                fieldID: .passwordConfirm,
                isNewPassword: true,
                isError: false,
                submitLabel: .go
            ) {
                performRegister(.createAccount)
            }
            .disabled(busy)
            .onChange(of: draft.passwordConfirm) {
                if !draft.passwordConfirm.isEmpty { draft.clearError() }
            }

            if let error = registrationErrorText { AuthErrorBanner(text: error) }

            AuthPrimaryButton(
                title: draft.pending == .createAccount ? "正在创建…" : "创建账号",
                loading: draft.pending == .createAccount,
                enabled: !busy,
                isDefaultAction: true
            ) {
                performRegister(.createAccount)
            }
        }
        .onAppear {
            email = draft.email
            showPassword = false
            showPasswordConfirm = false
            focus = .code
        }
        .onChange(of: draft.resendAt) {
            if draft.resendAt != nil { focus = .code }
        }

        AuthLegalFooter(origin: model.origin)
    }

    // MARK: - Actions

    private func submitEmailContinue() {
        let candidate = email
        guard !busy, !candidate.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        focus = nil
        Task {
            if let outcome = await model.continueEmail(candidate) {
                switch outcome {
                case .login(let normalized), .register(let normalized, _):
                    email = normalized
                }
            }
        }
    }

    private func submitPasswordLogin(_ account: String) {
        let secret = password
        guard !busy, !secret.isEmpty else { return }
        password = ""
        showPassword = false
        focus = nil
        Task { await model.login(account: account, password: secret) }
    }

    private func performRegister(_ action: EmailRegistration.Action) {
        guard !busy else { return }
        focus = nil
        if action == .createAccount {
            showPassword = false
            showPasswordConfirm = false
        }
        model.performRegistration(action)
    }

    private func backFromEmailStep() {
        guard !busy else { return }
        password = ""
        showPassword = false
        showPasswordConfirm = false
        focus = nil
        model.cancelEmailStep()
        focusEntryField()
    }

    private func sendSMS() {
        let target = number
        guard !target.isEmpty, !busy, (sentSMS?.resendWait() ?? 0) == 0 else { return }
        focus = nil
        Task {
            if await model.sendSMSCode(phone: target), number == target {
                smsCode = ""
                focus = .code
            }
        }
    }

    private func verifySMS() {
        guard canVerifySMS, !busy else { return }
        focus = nil
        let entered = smsCode
        Task { await model.verifySMSCode(entered) }
    }

    private func signInWithBrowser(_ provider: String) {
        guard !busy else { return }
        let app = self.model
        let sheet = self.browser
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

    // MARK: - Helpers

    private var savedLogin: some View {
        #if os(macOS)
        Button("使用已保存的登录重新连接") { Task { await model.retryResume() } }
            .buttonStyle(.link)
            .font(Theme.font(12))
        #else
        HStack(spacing: 12) {
            Button("重新连接") { Task { await model.retryResume() } }.buttonStyle(PillButtonStyle())
            Button("改用其他账号登录") { Task { await model.switchAccount() } }.buttonStyle(PillButtonStyle(danger: true))
        }
        #endif
    }

    private var separator: some View {
        Rectangle().fill(Theme.borderStrong).frame(width: 1, height: 17).accessibilityHidden(true)
    }

    private func clearSecrets() {
        password = ""
        showPassword = false
        showPasswordConfirm = false
        smsCode = ""
        focus = nil
    }

    private func focusEntryField() {
        focus = nil
        #if os(macOS)
        switch currentMode {
        case .email:
            focus = .email
        case .phone:
            if phone.isEmpty { focus = .phone }
        case .google, .apple:
            break
        }
        #endif
    }

    private func passwordField(
        label: String,
        prompt: String,
        text: Binding<String>,
        showText: Binding<Bool>,
        fieldID: Field,
        isNewPassword: Bool,
        isError: Bool,
        submitLabel: SubmitLabel,
        submit: @escaping () -> Void
    ) -> some View {
        AuthFieldContainer(label: label, active: focus == fieldID, isError: isError, trailingPadding: 4) {
            HStack(spacing: 4) {
                Group {
                    if showText.wrappedValue {
                        TextField(prompt, text: text)
                    } else {
                        SecureField(prompt, text: text)
                    }
                }
                .textContentType(isNewPassword ? .newPassword : .password)
                #if os(iOS)
                .textInputAutocapitalization(.never)
                #endif
                .focused($focus, equals: fieldID)
                .submitLabel(submitLabel)
                .onSubmit(submit)
                .accessibilityLabel(label)

                Button {
                    let wasFocused = focus == fieldID
                    showText.wrappedValue.toggle()
                    if wasFocused { Task { focus = fieldID } }
                } label: {
                    Image(systemName: showText.wrappedValue ? "eye.slash" : "eye")
                        .foregroundStyle(Theme.muted)
                        .frame(width: 36, height: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(showText.wrappedValue ? "隐藏\(label)" : "显示\(label)")
            }
        }
    }

    private func codeField<ButtonContent: View>(
        _ label: String,
        text: Binding<String>,
        submit: @escaping () -> Void,
        @ViewBuilder button: () -> ButtonContent
    ) -> some View {
        let trailingButton = button()
        return AuthFieldContainer(label: label, active: focus == .code) {
            HStack(spacing: 10) {
                TextField("输入 6 位验证码", text: Binding(
                    get: { text.wrappedValue },
                    set: { text.wrappedValue = AppModel.smsCodeInput($0) }
                ))
                .textContentType(.oneTimeCode)
                #if os(iOS)
                .keyboardType(.numberPad)
                #endif
                .focused($focus, equals: .code)
                .submitLabel(.next)
                .onSubmit(submit)
                .accessibilityLabel(label)
                separator
                trailingButton
            }
        }
    }

    #if os(macOS)
    private static let stepTitleFont = Theme.font(21, weight: .semibold)
    private static let hintFont = Theme.font(12.5)
    #else
    private static let stepTitleFont = Font.title2.weight(.semibold)
    private static let hintFont = Font.caption
    #endif
}

/// Concise single-line legal footer inside the auth card (`继续即同意 服务条款 和 隐私政策`).
struct AuthLegalFooter: View {
    let origin: String

    private var attributedText: AttributedString {
        var result = AttributedString("继续即同意 ")
        var terms = AttributedString("服务条款")
        terms.link = CoreOrigin.termsOfServiceURL(for: origin)
        terms.underlineStyle = .single
        let middle = AttributedString(" 和 ")
        var privacy = AttributedString("隐私政策")
        privacy.link = CoreOrigin.privacyPolicyURL(for: origin)
        privacy.underlineStyle = .single
        result.append(terms)
        result.append(middle)
        result.append(privacy)
        return result
    }

    var body: some View {
        Text(attributedText)
            .font(Self.font)
            .foregroundStyle(Theme.muted)
            .tint(Theme.muted)
            .multilineTextAlignment(.center)
            .frame(maxWidth: .infinity)
    }

    #if os(macOS)
    private static let font = Theme.font(12)
    #else
    private static let font = Font.caption
    #endif
}
