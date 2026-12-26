import SwiftUI
import NexClientKit

struct LoginView: View {
    @Bindable var model: AppModel
    @State private var account = ""
    @State private var password = ""
    @State private var showPassword = false
    @State private var phone = ""
    @State private var code = ""
    @State private var mode: LoginMode?
    @State private var editingOrigin = false
    @State private var originDraft = ""
    @State private var originError: String?
    @FocusState private var focus: Field?
    private enum Field { case account, password, phone, code }

    private var errorText: String? {
        if case .loggedOut(let error) = model.phase { return error }
        return nil
    }

    private var originLabel: String {
        let trimmed = model.origin.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? CoreOrigin.defaultString : trimmed
    }

    private var privacyURL: URL { CoreOrigin.privacyPolicyURL(for: originLabel) }

    private var currentMode: LoginMode? { LoginMode.current(mode, model.loginMethods) }

    var body: some View {
        ZStack {
            Theme.canvas.ignoresSafeArea()
            form
        }
        .foregroundStyle(Theme.foreground)
        .task(id: model.origin) {
            model.cancelSMSLogin()
            await model.loadLoginMethods()
        }
        .onChange(of: currentMode) {
            showPassword = false
            focus = nil
        }
        .alert("服务器地址", isPresented: $editingOrigin) {
            TextField(CoreOrigin.defaultString, text: $originDraft)
                .textInputAutocapitalization(.never).autocorrectionDisabled()
            Button("保存") {
                let candidate = originDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                if candidate.isEmpty {
                    model.origin = CoreOrigin.defaultString
                    originError = nil
                } else {
                    do {
                        model.origin = try CoreOrigin(candidate).string
                        originError = nil
                    } catch {
                        originError = CoreError.wrap(error).message
                    }
                }
            }
            Button("恢复默认") {
                model.origin = CoreOrigin.defaultString
                originError = nil
            }
            Button("取消", role: .cancel) {}
        } message: {
            Text("填写自托管 Core 根地址（HTTPS 或私有网络 / Tailscale HTTP）")
        }
    }

    private var form: some View {
        ScrollView {
            VStack(spacing: 14) {
                VStack(alignment: .leading, spacing: 16) {
                    HStack(spacing: 12) {
                        BrandMark(size: 42)
                        Text("登录 NexBot").font(.title2.weight(.semibold))
                    }
                    if let choice = model.accountChoice {
                        AccountChoiceView(model: model, choice: choice)
                            .onAppear { password = ""; showPassword = false; code = ""; focus = nil }
                    } else {
                        signInFields
                    }
                }
                .padding(24)
                .cardStyle(radius: IOSToneRadius.xl)
                .frame(maxWidth: 420)

                HStack(spacing: 10) {
                    Button {
                        originDraft = originLabel
                        editingOrigin = true
                    } label: {
                        HStack(spacing: 4) {
                            Text("服务器：\(originLabel)")
                            Image(systemName: "pencil").font(.caption2)
                        }
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .padding(.horizontal, 8).padding(.vertical, 6)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(model.accountChoice != nil || model.isLoggingIn || model.isSendingCode)

                    Text("·").font(.caption).foregroundStyle(Theme.muted)

                    Link("隐私政策", destination: privacyURL)
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .padding(.horizontal, 4).padding(.vertical, 6)
                }
            }
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 20).padding(.vertical, 40)
        }
        .scrollDismissesKeyboard(.interactively)
        .defaultScrollAnchor(.center)
        #if DEBUG
        .task { if let used = await DebugHooks.autoLogin(model) { mode = .password; account = used } }
        #endif
    }

    @ViewBuilder private var signInFields: some View {
        if model.loginMethods.password && model.loginMethods.sms {
            Picker("登录方式", selection: Binding(get: { currentMode ?? .password }, set: { mode = $0 })) {
                Text("邮箱").tag(LoginMode.password)
                Text("手机号").tag(LoginMode.phone)
            }
            .pickerStyle(.segmented).labelsHidden()
            .disabled(model.isLoggingIn || model.isSendingCode)
        }
        switch currentMode {
        case .password?: passwordFields
        case .phone?: phoneFields
        case nil: EmptyView()
        }
        if let errorText { Text(errorText).foregroundStyle(Theme.danger).font(.callout).accessibilityAddTraits(.isStaticText) }
        if let originError { Text(originError).foregroundStyle(Theme.danger).font(.footnote) }
        if model.loginMethods.hasExternalSignIn || model.isWaitingForBrowser {
            ExternalSignIn(model: model)
        }
        if model.hasSavedLogin {
            HStack(spacing: 12) {
                Button("重新连接") { Task { await model.retryResume() } }.buttonStyle(PillButtonStyle())
                Button("改用其他账号登录") { Task { await model.switchAccount() } }.buttonStyle(PillButtonStyle(danger: true))
            }
            .disabled(model.isLoggingIn || model.isSendingCode)
        }
        if !IOSAppUpdater.isStoreChannel {
            HStack(spacing: 6) {
                Text("没有账号？").foregroundStyle(Theme.muted)
                Link("去注册", destination: CoreOrigin.registerURL).foregroundStyle(Theme.brandInk)
            }
            .font(.footnote).frame(maxWidth: .infinity).padding(.top, 2)
        }
    }

    // MARK: 邮箱 + 密码

    @ViewBuilder private var passwordFields: some View {
        field("邮箱", active: focus == .account) {
            TextField("输入邮箱地址", text: $account)
                .textContentType(.username).keyboardType(.emailAddress)
                .textInputAutocapitalization(.never).autocorrectionDisabled()
                .focused($focus, equals: .account).submitLabel(.next)
                .onSubmit { focus = .password }
        }
        field("密码", active: focus == .password, trailingPadding: 4) {
            HStack(spacing: 4) {
                Group {
                    if showPassword {
                        TextField("输入密码", text: $password)
                    } else {
                        SecureField("输入密码", text: $password)
                    }
                }
                .textContentType(.password)
                .textInputAutocapitalization(.never).autocorrectionDisabled()
                .focused($focus, equals: .password).submitLabel(.go)
                .onSubmit(submit)
                Button { togglePasswordVisibility() } label: {
                    Image(systemName: showPassword ? "eye.slash" : "eye")
                        .font(.body)
                        .foregroundStyle(Theme.muted)
                        .frame(width: 36, height: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(model.isLoggingIn)
                .accessibilityLabel(showPassword ? "隐藏密码" : "显示密码")
            }
        }
        loginButton(disabled: disabled, action: submit)
    }

    private var disabled: Bool { model.isLoggingIn || account.trimmingCharacters(in: .whitespaces).isEmpty || password.isEmpty }

    private func togglePasswordVisibility() {
        let wasFocused = focus == .password
        showPassword.toggle()
        if wasFocused {
            Task { focus = .password }
        }
    }

    private func submit() {
        guard !disabled else { return }
        let secret = password
        password = ""
        showPassword = false
        focus = nil
        Task { await model.login(account: account, password: secret) }
    }

    // MARK: 手机号

    @ViewBuilder private var phoneFields: some View {
        field("手机号", active: focus == .phone) {
            HStack(spacing: 10) {
                Text("+86")
                    .font(.body.weight(.medium))
                    .monospacedDigit()
                    .foregroundStyle(Theme.foreground)
                    .fixedSize()
                Rectangle()
                    .fill(Theme.borderStrong)
                    .frame(width: 1, height: 17)
                    .accessibilityHidden(true)
                TextField("输入手机号", text: $phone)
                    .textContentType(.telephoneNumber).keyboardType(.phonePad)
                    .focused($focus, equals: .phone)
            }
        }
        field("短信验证码", active: focus == .code) {
            HStack(spacing: 10) {
                TextField("输入 6 位验证码", text: $code)
                    .textContentType(.oneTimeCode).keyboardType(.numberPad)
                    .onChange(of: code) { _, value in code = AppModel.smsCodeInput(value) }
                    .focused($focus, equals: .code)
                Rectangle()
                    .fill(Theme.borderStrong)
                    .frame(width: 1, height: 17)
                    .accessibilityHidden(true)
                SMSCodeButton(model: model, phone: phone, action: sendCode)
            }
        }
        loginButton(disabled: phoneDisabled, action: verify)
    }

    private var phoneDisabled: Bool {
        model.isLoggingIn || model.isSendingCode || !AppModel.isValidSMSCode(code)
            || model.smsLogin?.phone != phone.trimmingCharacters(in: .whitespaces)
    }

    private func sendCode() {
        let number = phone
        focus = nil
        Task {
            if await model.sendSMSCode(phone: number) { code = ""; focus = .code }
        }
    }

    private func verify() {
        guard !phoneDisabled else { return }
        let entered = code
        focus = nil
        Task { await model.verifySMSCode(entered) }
    }

    // MARK: Pieces

    private func loginButton(disabled: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(model.isLoggingIn ? "正在登录…" : "登录").font(.body.weight(.semibold))
                .foregroundStyle(Theme.primaryForeground).frame(maxWidth: .infinity).frame(height: 46)
                .background(Theme.primary, in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
        }
        .iosTonePress(.button)
        .disabled(disabled).opacity(disabled ? 0.45 : 1)
    }

    private func field<Content: View>(_ label: String, active: Bool, trailingPadding: CGFloat = 12, @ViewBuilder content: () -> Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
        return VStack(alignment: .leading, spacing: 6) {
            Text(label).font(.footnote.weight(.semibold))
            content()
                .padding(.leading, 12).padding(.trailing, trailingPadding).frame(height: 44)
                .background(active ? Theme.card : Theme.inset, in: shape)
                .overlay(
                    shape.strokeBorder(active ? Theme.brand : Theme.borderStrong, lineWidth: active ? 1 : 0.5)
                        .allowsHitTesting(false)
                )
        }
    }
}
