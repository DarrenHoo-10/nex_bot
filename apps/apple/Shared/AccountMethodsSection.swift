import SwiftUI
import NexClientKit

struct AccountMethodsSection: View {
    let workspace: WorkspaceStore
    var refresh = 0
    private struct Target: Identifiable {
        let id: AccountProvider
        let email: String
    }
    @State private var methods: AccountMethods?
    @State private var target: Target?
    @State private var failed = false
    @State private var reload = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let methods, !methods.email.isEmpty || !methods.providers.isEmpty {
                Text("登录方式").font(.subheadline.weight(.semibold)).accessibilityAddTraits(.isHeader)
                VStack(spacing: 0) {
                    if !methods.email.isEmpty {
                        row("邮箱", icon: "envelope", detail: methods.email, linked: true)
                    }
                    ForEach(methods.providers, id: \.self) { provider in
                        if !methods.email.isEmpty || provider != methods.providers.first { Divider().padding(.leading, 34) }
                        row(provider.title, icon: icon(provider), detail: provider == .phone ? methods.phone : "",
                            linked: methods.linked(provider), provider: provider)
                    }
                }
                .padding(.horizontal, 14)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 14))
                .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Theme.border))
            } else if failed {
                HStack {
                    Text("登录方式暂时无法加载").font(.callout).foregroundStyle(Theme.muted)
                    Button("重试") { reload += 1 }
                }
            }
        }
        .task(id: [refresh, reload]) {
            failed = false
            do {
                let current = try await workspace.client.accountMethods()
                if !Task.isCancelled { methods = current }
            } catch {
                if !Task.isCancelled { methods = nil; failed = true }
            }
        }
        .sheet(item: $target) { item in
            AccountLinkSheet(workspace: workspace, provider: item.id, email: item.email) {
                methods = nil
                reload += 1
            }
        }
    }

    private func icon(_ provider: AccountProvider) -> String {
        switch provider {
        case .phone: "iphone"
        case .apple: "applelogo"
        case .google: "g.circle"
        }
    }

    private func row(_ name: String, icon: String, detail: String, linked: Bool, provider: AccountProvider? = nil) -> some View {
        HStack(spacing: 12) {
            Image(systemName: icon).frame(width: 22).foregroundStyle(Theme.muted).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 3) {
                Text(name).font(.body.weight(.medium))
                if !detail.isEmpty || !linked {
                    Text(verbatim: linked ? detail : "未绑定").font(.caption).foregroundStyle(Theme.muted)
                }
            }
            Spacer(minLength: 4)
            if linked {
                Label("已绑定", systemImage: "checkmark.circle").font(.caption).foregroundStyle(Theme.brand).fixedSize()
            } else if let provider, let methods, methods.canBind {
                Button("绑定") { target = Target(id: provider, email: methods.email) }
                    .buttonStyle(.bordered).tint(Theme.brand).accessibilityLabel("绑定\(name)")
            }
        }
        .padding(.vertical, 12)
    }
}

private struct AccountLinkSheet: View {
    let workspace: WorkspaceStore
    let provider: AccountProvider
    let email: String
    let linked: () -> Void
    @Environment(\.dismiss) private var dismiss
    private enum Step {
        case verify
        case starting
        case sms(AccountLink)
        case browser(AccountLink)
        case ready(AccountLink, String)
    }
    @State private var step: Step
    @State private var phone = ""
    @State private var code = ""
    @State private var busy = false
    @State private var errorText: String?
    @State private var browser = BrowserSignIn()

    init(workspace: WorkspaceStore, provider: AccountProvider, email: String, linked: @escaping () -> Void) {
        self.workspace = workspace
        self.provider = provider
        self.email = email
        self.linked = linked
        _step = State(initialValue: provider == .phone ? .verify : .starting)
    }

    var body: some View {
        #if os(iOS)
        ScrollView { form }.presentationDetents([.medium, .large]).interactiveDismissDisabled(busy)
        #else
        form.frame(width: 400).interactiveDismissDisabled(busy)
        #endif
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Text("绑定\(provider.title)").font(.title3.bold())
                Spacer()
                if busy { ProgressView().controlSize(.small) }
                Button("取消", role: .cancel) { dismiss() }.buttonStyle(.plain).foregroundStyle(Theme.muted)
            }
            LabeledContent("NexBot 账号") {
                Text(verbatim: email.isEmpty ? (workspace.account?.displayName ?? "当前账号") : email)
            }
            .font(.callout)
            switch step {
            case .verify:
                verifyFields
            case .starting:
                ProgressView("正在准备 \(provider.title) 授权…")
                    .frame(maxWidth: .infinity).task { await startBrowser() }
            case .sms(let link):
                smsFields(link)
            case .browser(let link):
                ProgressView("正在等待 \(provider.title) 授权…")
                    .frame(maxWidth: .infinity).task { await authorize(link) }
            case .ready(let link, let label):
                LabeledContent(provider.title) { Text(verbatim: label) }
                primary("确认绑定") { confirm(link) }
            }
            if let errorText { Text(errorText).font(.callout).foregroundStyle(Theme.danger).fixedSize(horizontal: false, vertical: true) }
        }
        .padding(24).tint(Theme.brand).controlSize(.large).textFieldStyle(.roundedBorder)
        .disabled(busy)
        .onDisappear { browser.cancel(); code = "" }
    }

    @ViewBuilder private var verifyFields: some View {
        if provider == .phone {
            HStack {
                Text("+86").foregroundStyle(Theme.muted)
                TextField("手机号", text: $phone)
                    #if os(iOS)
                    .keyboardType(.phonePad).textContentType(.telephoneNumber)
                    #endif
            }
            primary("获取验证码", action: start)
                .disabled(number.isEmpty)
        } else {
            primary("前往 \(provider.title) 授权") {
                errorText = nil
                step = .starting
            }
        }
    }

    @ViewBuilder private func smsFields(_ link: AccountLink) -> some View {
        Text("验证码已发送至 \(number)").font(.callout).foregroundStyle(Theme.muted)
        HStack {
            TextField("短信验证码", text: $code).textContentType(.oneTimeCode)
                #if os(iOS)
                .keyboardType(.numberPad)
                #endif
                .onSubmit { confirm(link) }
            TimelineView(.periodic(from: .now, by: 1)) { context in
                let wait = max(0, Int(link.resendAt.timeIntervalSince(context.date).rounded(.up)))
                Button(wait > 0 ? "\(wait) 秒后重发" : "重新发送") { restart() }
                    .font(.callout.monospacedDigit()).buttonStyle(.plain).disabled(wait > 0)
            }
        }
        primary("验证并绑定") { confirm(link) }.disabled(otp.isEmpty)
        Button("更换号码") { phone = ""; restart() }.buttonStyle(.plain).foregroundStyle(Theme.brand)
    }

    private func primary(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) { Text(title).frame(maxWidth: .infinity) }.primaryProminentButton()
    }

    private var number: String { phone.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var otp: String { code.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func restart(_ message: String? = nil) {
        code = ""; errorText = message; step = .verify
    }

    private func start() {
        guard !busy, provider == .phone, !number.isEmpty else { return }
        let target = number
        busy = true; errorText = nil
        Task {
            defer { busy = false }
            do {
                let link = try await workspace.client.startAccountLink(provider, phone: target)
                step = .sms(link)
            } catch { report(error) }
        }
    }

    private func startBrowser() async {
        busy = true; errorText = nil
        defer { busy = false }
        do {
            let link = try await workspace.client.startAccountLink(provider)
            guard !Task.isCancelled else { return }
            step = .browser(link)
        } catch {
            if !Task.isCancelled { restart(); report(error) }
        }
    }

    private func authorize(_ link: AccountLink) async {
        guard let url = link.authorizeURL, browser.open(url) else { restart("无法打开浏览器，请重试"); return }
        defer { browser.cancel() }
        var next = Date().addingTimeInterval(2)
        var returned = false
        while !Task.isCancelled && Date() < link.expiresAt {
            switch browser.result {
            case .closed: restart(); return
            case .failed: restart("授权未完成，请重试"); return
            case .returned where !returned: returned = true; next = Date()
            default: break
            }
            if Date() >= next {
                do {
                    if let label = try await workspace.client.pollAccountLink(link) {
                        guard !Task.isCancelled, browser.result != .closed, browser.result != .failed else { restart(); return }
                        step = .ready(link, label)
                        return
                    }
                } catch {
                    if Task.isCancelled { return }
                    let failure = CoreError.wrap(error)
                    if failure.kind != .network && (failure.status ?? 0) < 500 {
                        if failure.status == 400 {
                            let raw = failure.message.trimmingCharacters(in: .whitespacesAndNewlines)
                            restart((!raw.isEmpty && raw != CoreError.statusText(400)) ? raw : "授权未完成，请重试")
                        }
                        else { restart(); report(failure) }
                        return
                    }
                }
                next = Date().addingTimeInterval(2)
            }
            do { try await Task.sleep(for: .milliseconds(200)) } catch { return }
        }
        if !Task.isCancelled { restart("验证已过期，请重试") }
    }

    private func confirm(_ link: AccountLink) {
        guard !busy, provider != .phone || !otp.isEmpty else { return }
        guard Date() < link.expiresAt else { restart("验证已过期，请重试"); return }
        let answer = provider == .phone ? otp : nil
        code = ""; busy = true; errorText = nil
        Task {
            defer { busy = false }
            do {
                try await workspace.client.confirmAccountLink(link, code: answer)
                linked()
                dismiss()
            } catch { report(error) }
        }
    }

    private func report(_ error: Error) {
        let failure = CoreError.wrap(error)
        let raw = failure.message.trimmingCharacters(in: .whitespacesAndNewlines)
        let hasServerMessage = !raw.isEmpty && (failure.status.map { raw != CoreError.statusText($0) } ?? true)
        switch failure.status {
        case 409: restart(hasServerMessage ? raw : "\(provider.title)已绑定其他账号，两个账号的数据不会合并。")
        case 410: restart(hasServerMessage ? raw : "验证已过期，请重试")
        case 400:
            if case .sms = step { errorText = hasServerMessage ? raw : "验证码不正确，请重新输入" }
            else if case .verify = step {
                errorText = hasServerMessage ? raw : (provider == .phone ? "请输入正确的手机号" : "授权未完成，请重试")
            }
            else { restart(failure.message) }
        default: errorText = failure.message
        }
    }
}
