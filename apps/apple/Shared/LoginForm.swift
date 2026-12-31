import SwiftUI
import NexClientKit

/// Shared login steps with direct sign-in buttons on iOS and the macOS method selector.
/// Step 1: unified entry -> Step 2a (password) / Step 2b (create account) /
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
    @Environment(\.compactAuth) private var compact
    @Environment(\.denseAuth) private var dense
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var apple = AppleSignIn()
    @State private var focus: Field?
    #else
    @FocusState private var focus: Field?
    #endif
    @State private var shakeField: Field?

    private enum Field { case email, password, passwordConfirm, phone, code }

    private var currentMode: LoginMode { LoginMode.current(mode, model.loginMethods) }
    private var busy: Bool {
        model.isLoggingIn || model.isSendingCode || model.isContinuingEmail || model.isRegisteringEmail
    }
    private var number: String { phone.trimmingCharacters(in: .whitespaces) }
    private var sentSMS: SMSLogin? { model.smsLogin.flatMap { $0.phone == number ? $0 : nil } }
    private var canVerifySMS: Bool { sentSMS != nil && AppModel.isValidSMSCode(smsCode) }

    private func primaryButtonEnabled(_ inputIsValid: Bool) -> Bool {
        #if os(iOS)
        return !busy
        #else
        return inputIsValid && !busy
        #endif
    }

    #if os(iOS)
    private var step: AuthStep {
        if model.waitingBrowserProvider != nil { return .waiting }
        if model.accountChoice != nil { return .choice }
        if model.emailLoginAddress != nil { return .password }
        if model.registration != nil { return .register }
        if mode == .phone && model.loginMethods.sms { return .phone }
        return .entry
    }

    private var spacing: CGFloat { dense ? 6 : compact ? 8 : 14 }
    #else
    private let spacing: CGFloat = 14
    #endif

    var body: some View {
        #if os(iOS)
        let gap: CGFloat = compact ? 6 : step == .entry ? 16 : 12
        #else
        let gap: CGFloat = 18
        #endif
        VStack(alignment: .leading, spacing: gap) {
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
        #if os(iOS)
        .animation(.easeOut(duration: reduceMotion ? 0.16 : 0.22), value: step)
        .transformPreference(AuthPresentationKey.self) { value in
            if model.accountChoice == nil {
                let hidden = (focus == .password && !showPassword) || (focus == .passwordConfirm && !showPasswordConfirm)
                value = AuthPresentation(step: step, busy: busy, privateEntry: hidden, error: registrationErrorText ?? originError)
            }
        }
        .onChange(of: step) { previous, next in
            switch next {
            case .phone: focus = .phone
            case .entry: focus = previous == .waiting || !model.loginMethods.password ? nil : .email
            case .password: focus = .password
            case .register: focus = .code
            default: focus = nil
            }
        }
        #endif
        .task(id: model.origin) {
            model.cancelSMSLogin()
            await model.loadLoginMethods()
        }
        .onAppear { focusEntryField() }
        .onChange(of: currentMode) {
            showPassword = false
            showPasswordConfirm = false
            #if os(macOS)
            if model.emailLoginAddress == nil && model.registration == nil && model.accountChoice == nil {
                focusEntryField()
            }
            #endif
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
        #if os(iOS)
        let methods = model.loginMethods
        if step == .phone {
            AuthBackButton(disabled: busy) {
                mode = nil
                model.clearLoginError()
            }
            Text("手机号登录").font(Self.stepTitleFont).accessibilityAddTraits(.isHeader)
            phoneEntryBody
        } else {
            Text("登录或注册 NexBot").font(Self.stepTitleFont).accessibilityAddTraits(.isHeader)
            if methods.password {
                VStack(alignment: .leading, spacing: spacing) { emailEntryBody }
            } else {
                if let error = phaseErrorText { AuthErrorBanner(text: error) }
                if let originError { AuthErrorBanner(text: originError) }
            }

            if methods.hasExternalSignIn || methods.sms {
                VStack(spacing: 9) {
                    if methods.password {
                        Text("或使用其他方式").font(.caption).foregroundStyle(Theme.muted)
                    }
                    if methods.apple {
                        AppleSignInButtonView(disabled: busy, action: signInWithApple)
                            .accessibilityIdentifier("login-method-apple")
                    }
                    if methods.sms || methods.google {
                        HStack(spacing: 9) {
                            if methods.sms {
                                methodButton(.phone) {
                                    model.clearLoginError()
                                    mode = .phone
                                }
                            }
                            if methods.google {
                                methodButton(.google) { signInWithBrowser("google") }
                            }
                        }
                    }
                }
            }
            if model.hasSavedLogin { savedLogin.disabled(busy) }
        }
        AuthLegalFooter(origin: model.origin)
        #else
        HStack(spacing: 11) {
            BrandMark(size: 38)
            Text("登录或注册 NexBot").font(Theme.font(21, weight: .semibold))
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
                AppleSignInButtonView(disabled: busy) { signInWithBrowser("apple") }
            }

            if model.hasSavedLogin {
                savedLogin.disabled(busy)
            }
        }

        AuthLegalFooter(origin: model.origin)
        #endif
    }

    #if os(iOS)
    private func methodButton(_ method: LoginMode, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 6) {
                LoginMethodIcon(mode: method)
                Text(method.title).font(.subheadline.weight(.medium))
            }
            .padding(.horizontal, 6)
            .frame(maxWidth: .infinity, minHeight: 46)
            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 12))
            .contentShape(Rectangle())
        }
        .iosTonePress(.button)
        .disabled(busy)
        .accessibilityIdentifier("login-method-\(method.rawValue)")
    }
    #endif

    @ViewBuilder
    private var emailEntryBody: some View {
        AuthFieldContainer(label: "邮箱", active: focus == .email, isError: phaseErrorText != nil,
                           shake: shakeField == .email) {
            #if os(iOS)
            AuthInput(prompt: "输入邮箱地址", label: "邮箱", text: $email, focused: $focus.authFocus(.email),
                      frozen: busy, type: .username, keyboard: .emailAddress, returnKey: .continue, submit: submitEmailContinue)
            #else
            TextField("输入邮箱地址", text: $email)
                .textContentType(.username)
                .focused($focus, equals: .email)
                .submitLabel(.continue)
                .onSubmit(submitEmailContinue)
                .accessibilityLabel("邮箱")
            #endif
        }
        #if os(macOS)
        .disabled(busy)
        #endif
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
            enabled: primaryButtonEnabled(!email.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty),
            isDefaultAction: true,
            action: submitEmailContinue
        )
    }

    @ViewBuilder
    private var phoneEntryBody: some View {
        AuthFieldContainer(label: "手机号", active: focus == .phone, shake: shakeField == .phone) {
            HStack(spacing: 10) {
                Text("+86").fontWeight(.medium).monospacedDigit().fixedSize()
                separator
                #if os(iOS)
                AuthInput(prompt: "输入 11 位手机号", label: "手机号", text: $phone, focused: $focus.authFocus(.phone),
                          frozen: busy, type: .telephoneNumber, keyboard: .phonePad, submit: sendSMS)
                #else
                TextField("输入 11 位手机号", text: $phone)
                    .focused($focus, equals: .phone)
                    .onSubmit(sendSMS)
                    .accessibilityLabel("手机号")
                #endif
            }
        }
        #if os(macOS)
        .disabled(busy)
        #endif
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
            #if os(macOS)
            .disabled(busy)
            #endif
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
            enabled: primaryButtonEnabled(canVerifySMS),
            isDefaultAction: true,
            action: verifySMS
        )
    }

    // MARK: - Step 2a: Email password login

    @ViewBuilder
    private func emailLoginStep(_ loginEmail: String) -> some View {
        #if os(iOS)
        HStack {
            AuthBackButton(disabled: busy, action: backFromEmailStep)
                .layoutPriority(1)
            Spacer(minLength: 6)
            AuthIdentityPill(mode: .email, text: loginEmail)
        }
        Text("输入密码").font(Self.stepTitleFont).accessibilityAddTraits(.isHeader)
        #else
        AuthBackButton(disabled: busy, action: backFromEmailStep)

        Text("输入密码")
            .font(Self.stepTitleFont)
            .foregroundStyle(Theme.foreground)

        AuthIdentityPill(mode: .email, text: loginEmail)
        #endif

        VStack(alignment: .leading, spacing: spacing) {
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
            #if os(macOS)
            .disabled(busy)
            #endif
            .onChange(of: password) {
                if !password.isEmpty, phaseErrorText != "账号已创建，请输入密码登录" {
                    model.clearLoginError()
                }
            }

            if let error = phaseErrorText { AuthErrorBanner(text: error) }

            AuthPrimaryButton(
                title: model.isLoggingIn ? "正在登录…" : "登录",
                loading: model.isLoggingIn,
                enabled: primaryButtonEnabled(!password.isEmpty),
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

        #if os(iOS)
        HStack {
            AuthBackButton(disabled: busy, action: backFromEmailStep)
                .layoutPriority(1)
            Spacer(minLength: 6)
            if dense {
                Text("创建账号").font(.headline).accessibilityAddTraits(.isHeader)
            } else {
                AuthIdentityPill(mode: .email, text: draft.email)
            }
        }
        if !dense { Text("创建账号").font(Self.stepTitleFont).accessibilityAddTraits(.isHeader) }
        #else
        AuthBackButton(disabled: busy, action: backFromEmailStep)

        Text("创建账号")
            .font(Self.stepTitleFont)
            .foregroundStyle(Theme.foreground)

        AuthIdentityPill(mode: .email, text: draft.email)
        #endif

        VStack(alignment: .leading, spacing: spacing) {
            VStack(alignment: .leading, spacing: 6) {
                codeField("邮箱验证码", text: $draft.code, submit: { focus = .password }) {
                    VerificationCodeButton(
                        resendAt: draft.resendAt,
                        sending: draft.pending == .sendCode,
                        canSend: !busy,
                        action: { performRegister(.sendCode) }
                    )
                }
                #if os(macOS)
                .disabled(busy)
                #endif
                .onChange(of: draft.code) {
                    if !draft.code.isEmpty { draft.clearError() }
                }

                #if os(iOS)
                if !compact {
                    Text("验证码已发送，10 分钟内有效").font(Self.hintFont).foregroundStyle(Theme.muted)
                }
                #else
                Text("验证码已发送，10 分钟内有效")
                    .font(Self.hintFont)
                    .foregroundStyle(Theme.muted)
                #endif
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
            #if os(macOS)
            .disabled(busy)
            #endif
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
            #if os(macOS)
            .disabled(busy)
            #endif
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

        #if os(iOS)
        if !compact { AuthLegalFooter(origin: model.origin) }
        #else
        AuthLegalFooter(origin: model.origin)
        #endif
    }

    // MARK: - Actions

    private func submitEmailContinue() {
        let candidate = email
        guard !busy else { return }
        guard !candidate.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            focusAndShake(.email)
            return
        }
        #if os(macOS)
        focus = nil
        #endif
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
        guard !busy else { return }
        guard !secret.isEmpty else {
            focusAndShake(.password)
            return
        }
        showPassword = false
        #if os(macOS)
        password = ""
        focus = nil
        #endif
        Task {
            await model.login(account: account, password: secret)
            #if os(iOS)
            password = ""
            #endif
        }
    }

    private func performRegister(_ action: EmailRegistration.Action) {
        guard !busy else { return }
        #if os(iOS)
        if action == .createAccount, let draft = model.registration {
            if !AppModel.isValidSMSCode(draft.code) {
                focusAndShake(.code)
                return
            }
            if draft.password.unicodeScalars.count < 8 {
                focusAndShake(.password)
                return
            }
            if draft.password != draft.passwordConfirm {
                focusAndShake(.passwordConfirm)
                return
            }
        }
        #endif
        #if os(macOS)
        focus = nil
        #endif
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
        #if os(macOS)
        focus = nil
        #endif
        model.cancelEmailStep()
        #if os(macOS)
        focusEntryField()
        #endif
    }

    private func sendSMS() {
        let target = number
        guard !target.isEmpty, !busy, (sentSMS?.resendWait() ?? 0) == 0 else { return }
        #if os(macOS)
        focus = nil
        #endif
        Task {
            if await model.sendSMSCode(phone: target), number == target {
                smsCode = ""
                focus = .code
            }
        }
    }

    private func verifySMS() {
        guard !busy else { return }
        guard !number.isEmpty else {
            focusAndShake(.phone)
            return
        }
        guard canVerifySMS else {
            focusAndShake(.code)
            return
        }
        #if os(macOS)
        focus = nil
        #endif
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

    private func focusAndShake(_ field: Field) {
        focus = field
        shakeField = nil
        DispatchQueue.main.async { shakeField = field }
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
        AuthFieldContainer(label: label, active: focus == fieldID, isError: isError,
                           shake: shakeField == fieldID, trailingPadding: 4) {
            HStack(spacing: 4) {
                #if os(iOS)
                AuthInput(prompt: prompt, label: label, text: text, focused: $focus.authFocus(fieldID),
                          frozen: busy, type: isNewPassword ? .newPassword : .password, secure: !showText.wrappedValue,
                          returnKey: isNewPassword && fieldID == .password ? .next : .go, submit: submit)
                #else
                Group {
                    if showText.wrappedValue {
                        TextField(prompt, text: text)
                    } else {
                        SecureField(prompt, text: text)
                    }
                }
                .textContentType(isNewPassword ? .newPassword : .password)
                .focused($focus, equals: fieldID)
                .submitLabel(submitLabel)
                .onSubmit(submit)
                .accessibilityLabel(label)
                #endif

                Button {
                    let wasFocused = focus == fieldID
                    showText.wrappedValue.toggle()
                    if wasFocused { Task { focus = fieldID } }
                } label: {
                    Image(systemName: showText.wrappedValue ? "eye.slash" : "eye")
                        .foregroundStyle(Theme.muted)
                        #if os(iOS)
                        .frame(width: 44, height: 44)
                        #else
                        .frame(width: 36, height: 44)
                        #endif
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                #if os(iOS)
                .disabled(busy)
                #endif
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
        return AuthFieldContainer(label: label, active: focus == .code, shake: shakeField == .code) {
            #if os(iOS)
            let layout = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(spacing: 4)) : AnyLayout(HStackLayout(spacing: 10))
            layout {
                AuthInput(prompt: "输入 6 位验证码", label: label, text: Binding(
                    get: { text.wrappedValue }, set: { text.wrappedValue = AppModel.smsCodeInput($0) }
                ), focused: $focus.authFocus(.code), frozen: busy, type: .oneTimeCode,
                          keyboard: .numberPad, returnKey: .next, submit: submit)
                if !typeSize.isAccessibilitySize { separator }
                trailingButton
            }
            #else
            HStack(spacing: 10) {
                TextField("输入 6 位验证码", text: Binding(
                    get: { text.wrappedValue },
                    set: { text.wrappedValue = AppModel.smsCodeInput($0) }
                ))
                .textContentType(.oneTimeCode)
                .focused($focus, equals: .code)
                .submitLabel(.next)
                .onSubmit(submit)
                .accessibilityLabel(label)
                separator
                trailingButton
            }
            #endif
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
        #if os(iOS)
        HStack(spacing: 4) {
            Text("继续即同意")
            Link(destination: CoreOrigin.termsOfServiceURL(for: origin)) {
                Text("服务条款").underline().chatHitTarget()
            }
            Text("和")
            Link(destination: CoreOrigin.privacyPolicyURL(for: origin)) {
                Text("隐私政策").underline().chatHitTarget()
            }
        }
        .font(Self.font)
        .foregroundStyle(Theme.muted)
        .tint(Theme.muted)
        .multilineTextAlignment(.center)
        .frame(maxWidth: .infinity)
        #else
        Text(attributedText)
            .font(Self.font)
            .foregroundStyle(Theme.muted)
            .tint(Theme.muted)
            .multilineTextAlignment(.center)
            .frame(maxWidth: .infinity)
        #endif
    }

    #if os(macOS)
    private static let font = Theme.font(12)
    #else
    private static let font = Font.caption
    #endif
}
