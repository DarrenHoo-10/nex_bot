import SwiftUI
import CoreImage.CIFilterBuiltins
import NexClientKit

/// 飞书应用列表与添加应用。
struct FeishuDetailView: View {
    let workspace: WorkspaceStore
    @Environment(\.openURL) private var openURL
    @State private var selectedBotID = ""
    private var botID: String { workspace.feishuReceiverID(selection: selectedBotID) }
    @State private var manual = false
    @State private var adding = false
    @State private var bindCodes: [String: String] = [:]
    @State private var confirmingRemove: FeishuAppView?
    @State private var busy = false
    @State private var errorText: String?

    private var feishu: FeishuState? { workspace.state?.feishu }
    private var apps: [FeishuAppView] { feishu?.apps ?? [] }
    private var job: FeishuJob? { feishu?.job }
    private var auth: FeishuJob? { feishu?.userAuth }
    private var showAdd: Bool { apps.isEmpty || adding || job?.isRunning == true || job?.stage == "error" }

    var body: some View {
        Group {
            ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if let errorText { InlineBanner(text: errorText) }
                if showAdd { setup }
                if !apps.isEmpty {
                    VStack(spacing: 0) {
                        ForEach(Array(apps.enumerated()), id: \.element.id) { index, app in
                            if index > 0 { Divider().overlay(Theme.border) }
                            row(app)
                        }
                    }
                    .padding(.horizontal, 14).cardStyle()
                }
                FeishuStickersView(workspace: workspace)
                FeishuDeliveryView(workspace: workspace)
            }
            .padding(.horizontal, 16).padding(.top, 12).padding(.bottom, 32)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .background(Theme.canvas)
        .navigationTitle("飞书")
        .navigationBarTitleDisplayMode(.inline)
        .toolbarRole(.editor)
        .toolbarBackground(Theme.canvas, for: .navigationBar)
        .toolbar {
            if !apps.isEmpty && !showAdd {
                ToolbarItem(placement: .topBarTrailing) { Button("添加飞书应用", systemImage: "plus") { adding = true; errorText = nil } }
            }
        }
        .refreshable { await workspace.refresh() }
        .sheet(isPresented: $manual) {
            FeishuManualSheet(workspace: workspace, botID: botID) { manual = false }
        }
        }
        .iosToneConfirmSheet(
            item: $confirmingRemove,
            title: { "移除「\($0.displayName)」？" },
            confirmTitle: { _ in "确认移除" },
            destructive: true,
            onConfirm: { app in run { try await workspace.removeFeishu(appID: app.id) } }
        )
        .task(id: feishu?.needsPolling == true) { await poll() }
        .onChange(of: apps.count) { old, new in if new > old { adding = false; selectedBotID = "" } }
    }

    @ViewBuilder private func row(_ app: FeishuAppView) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                NavigationLink { FeishuAppScreen(workspace: workspace, appID: app.id) } label: {
                    HStack(spacing: 12) {
                        FeishuAvatar(app: app)
                        VStack(alignment: .leading, spacing: 3) {
                            Text(app.displayName).font(.subheadline.weight(.semibold)).foregroundStyle(Theme.foreground)
                            Text("接收助手 \(app.botName) · \(app.groupCount) 个群").font(.caption).foregroundStyle(Theme.muted)
                            Text(app.statusLabel).font(.caption.weight(.medium)).foregroundStyle(app.statusTint)
                        }
                        Spacer(minLength: 0)
                    }
                    .contentShape(Rectangle())
                }
                .iosTonePress(.row)
                Menu {
                    if app.status == "error" { Button("重新连接") { run { try await workspace.setFeishuEnabled(appID: app.id, true) } } }
                    if !app.ownerBound { Button("绑定主人") { run { bindCodes[app.id] = try await workspace.startFeishuBind(appID: app.id) } } }
                    Button(app.userAuthorized ? "重新授权文档" : "授权文档访问") { run { try await workspace.startFeishuUserAuth(appID: app.id) } }
                    Button(app.enabled ? "停用" : "启用") { run { try await workspace.setFeishuEnabled(appID: app.id, !app.enabled) } }
                    Button("移除", role: .destructive) { confirmingRemove = app }
                } label: { Image(systemName: "ellipsis.circle").font(.body).foregroundStyle(Theme.muted).frame(width: 36, height: 36) }
                .disabled(busy)
                .accessibilityLabel("更多操作")
            }
            if let status = app.profileStatusLabel { Text(status).font(.caption).foregroundStyle(Theme.muted) }
            if app.status == "error", let appError = app.error { Text(appError).font(.caption).foregroundStyle(Theme.danger) }
            if let code = bindCodes[app.id], !app.ownerBound {
                Text("在飞书私聊机器人发送 \(code)，10 分钟内有效").font(.footnote).foregroundStyle(Theme.muted).textSelection(.enabled)
            }
            if let auth, auth.appID == app.id {
                if auth.isRunning, let url = auth.url {
                    VStack(alignment: .leading, spacing: 10) {
                        FeishuQRView(text: url)
                        Text("用飞书扫码完成文档授权").font(.footnote).foregroundStyle(Theme.muted)
                        HStack(spacing: 10) {
                            if let link = URL(string: url), Markdown.isOpenable(link) {
                                Button("打开飞书授权页") { openURL(link) }.buttonStyle(PillButtonStyle(primary: true))
                            }
                            Button("取消") { run { try await workspace.cancelFeishuUserAuth() } }.buttonStyle(PillButtonStyle()).disabled(busy)
                        }
                    }
                } else if auth.stage == "error", let authError = auth.error { Text(authError).font(.caption).foregroundStyle(Theme.danger) }
            }
        }
        .padding(.vertical, 12)
    }

    @ViewBuilder private var setup: some View {
        VStack(alignment: .leading, spacing: 16) {
            if let job, job.stage == "qr", let qr = job.qrValue(origin: workspace.client.origin) {
                VStack(alignment: .leading, spacing: 12) {
                    FeishuQRView(text: qr)
                    Text("用飞书「扫一扫」扫码并确认，完成后自动连接。").font(.footnote).foregroundStyle(Theme.muted)
                    HStack(spacing: 10) {
                        if let rawURL = job.url, let link = URL(string: rawURL), Markdown.isOpenable(link) {
                            Button("打开飞书授权页") { openURL(link) }.buttonStyle(PillButtonStyle(primary: true))
                        }
                        Button("取消") { run { try await workspace.cancelFeishuRegister() } }.buttonStyle(PillButtonStyle()).disabled(busy)
                    }
                }
            } else if job?.stage == "preparing" {
                HStack(spacing: 10) {
                    ProgressView().controlSize(.small)
                    Text("正在生成二维码…").font(.footnote).foregroundStyle(Theme.muted)
                    Spacer()
                    Button("取消") { run { try await workspace.cancelFeishuRegister() } }.buttonStyle(PillButtonStyle()).disabled(busy)
                }
            } else {
                if let job, job.stage == "error", let jobError = job.error { InlineBanner(text: jobError) }
                Picker("接收助手", selection: Binding(get: { botID }, set: { selectedBotID = $0 })) {
                    Text("请选择助手").tag("")
                    ForEach(workspace.bots) { bot in Text(bot.name).tag(bot.id) }
                }
                .pickerStyle(.menu)
                HStack(spacing: 10) {
                    Button { run { try await workspace.startFeishuRegister(botID: botID) } } label: {
                        HStack(spacing: 6) { if busy { ProgressView().controlSize(.small) }; Text("扫码创建应用") }
                    }
                    .buttonStyle(PillButtonStyle(primary: true)).disabled(busy || botID.isEmpty)
                    Button("使用已有应用") { errorText = nil; manual = true }
                        .buttonStyle(PillButtonStyle()).disabled(busy || botID.isEmpty)
                    if !apps.isEmpty { Button("取消") { adding = false; selectedBotID = "" }.buttonStyle(PillButtonStyle()).disabled(busy) }
                }
            }
        }
    }

    /// Register and user-auth jobs change server state without a request from us: poll until they settle.
    private func poll() async {
        while workspace.state?.feishu?.needsPolling == true {
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            guard !Task.isCancelled else { return }
            await workspace.refresh()
        }
    }

    private func run(_ work: @escaping () async throws -> Void) {
        busy = true; errorText = nil
        Task {
            defer { busy = false }
            do { try await work() } catch { errorText = coreMessage(error) }
            await workspace.refresh()
        }
    }
}

/// 单个飞书应用：只管理每个群的回复模式与系统上下文。
struct FeishuAppScreen: View {
    let workspace: WorkspaceStore
    let appID: String
    @State private var busy = false
    @State private var errorText: String?

    var body: some View {
        ScrollView {
            if let app = workspace.state?.feishu?.app(appID) {
                VStack(alignment: .leading, spacing: 16) {
                    FeishuAppOverview(workspace: workspace, app: app, busy: busy) { botID in
                        run { try await workspace.changeFeishuReceiver(appID: app.id, botID: botID) }
                    }
                    if app.status == "error" {
                        VStack(alignment: .leading, spacing: 8) {
                            InlineBanner(text: app.error ?? "连接异常")
                            Button("重新连接") { run { try await workspace.setFeishuEnabled(appID: app.id, true) } }
                                .buttonStyle(PillButtonStyle(primary: true)).disabled(busy)
                        }
                    }
                    else if app.status == "busy" { InlineBanner(text: "另一个程序正在使用这个应用的长连接") }
                    else if !app.enabled {
                        HStack {
                            Text("已停用，不收发消息").font(.footnote).foregroundStyle(Theme.muted)
                            Spacer()
                            Button("启用") { run { try await workspace.setFeishuEnabled(appID: app.id, true) } }.buttonStyle(PillButtonStyle()).disabled(busy)
                        }
                    }
                    if let errorText { InlineBanner(text: errorText) }
                    FeishuGroupsView(workspace: workspace, app: app)
                }
                .padding(.horizontal, 16).padding(.top, 12).padding(.bottom, 32)
                .frame(maxWidth: .infinity, alignment: .leading)
            } else {
                Text("应用已移除").font(.footnote).foregroundStyle(Theme.muted).padding(.top, 40).frame(maxWidth: .infinity)
            }
        }
        .background(Theme.canvas)
        .navigationTitle("")
        .navigationBarTitleDisplayMode(.inline)
        .toolbarRole(.editor)
        .toolbarBackground(Theme.canvas, for: .navigationBar)
    }

    private func run(_ work: @escaping () async throws -> Void) {
        busy = true; errorText = nil
        Task {
            defer { busy = false }
            do { try await work() } catch { errorText = coreMessage(error) }
            await workspace.refresh()
        }
    }
}

private struct FeishuFieldNoteIOS: Equatable {
    let text: String
    let isError: Bool
}

// 使用已有应用（兜底）：粘贴 App ID / Secret，主人稍后用绑定码绑定。
private struct FeishuManualSheet: View {
    let workspace: WorkspaceStore
    let botID: String
    let close: () -> Void
    @Environment(\.openURL) private var openURL
    @State private var appID = ""
    @State private var secret = ""
    @State private var brand = "feishu"
    @State private var busy = false
    @State private var errorText: String?
    @State private var notes: [FeishuCredentialField: FeishuFieldNoteIOS] = [:]
    @State private var programmatic: [FeishuCredentialField: String] = [:]
    @FocusState private var focusedField: FeishuCredentialField?

    private var consoleURL: URL {
        URL(string: brand == "lark" ? "https://open.larksuite.com/app" : "https://open.feishu.cn/app")!
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("品牌").font(.footnote.weight(.semibold))
                        Picker("品牌", selection: $brand) {
                            Text("飞书").tag("feishu")
                            Text("Lark").tag("lark")
                        }
                        .pickerStyle(.segmented)
                        .disabled(busy)
                    }
                    credField(
                        field: .appId,
                        title: "App ID",
                        subtitle: "凭证与基础信息",
                        placeholder: "cli_…",
                        secure: false,
                        text: $appID
                    )
                    credField(
                        field: .appSecret,
                        title: "App Secret",
                        subtitle: nil,
                        placeholder: "32 位字母和数字",
                        secure: true,
                        text: $secret
                    )
                    if let errorText { InlineBanner(text: errorText) }
                    PrimaryButton(title: busy ? "连接中…" : "保存并连接", busy: busy, brand: true) {
                        submit()
                    }
                    .disabled(busy || botID.isEmpty)
                    HStack {
                        Button { openURL(consoleURL) } label: {
                            HStack(spacing: 4) {
                                Text("打开开发者后台")
                                Image(systemName: "arrow.up.right").font(.caption)
                            }
                            .font(.footnote)
                            .foregroundStyle(Theme.muted)
                        }
                        .iosTonePress(.button)
                        Spacer()
                    }
                }
                .padding(16)
            }
            .background(Theme.canvas)
            .navigationTitle("使用已有应用")
            .navigationBarTitleDisplayMode(.inline)
            .toolbarRole(.editor)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("返回") { close() }.disabled(busy)
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationCornerRadius(IOSToneRadius.xl)
        .onChange(of: appID) { oldValue, newValue in
            if consumeProgrammatic(.appId, value: newValue) { return }
            handleChange(field: .appId, old: oldValue, new: newValue)
        }
        .onChange(of: secret) { oldValue, newValue in
            if consumeProgrammatic(.appSecret, value: newValue) { return }
            handleChange(field: .appSecret, old: oldValue, new: newValue)
        }
    }

    private func credField(
        field: FeishuCredentialField,
        title: String,
        subtitle: String?,
        placeholder: String,
        secure: Bool,
        text: Binding<String>
    ) -> some View {
        let note = notes[field]
        let isError = note?.isError == true
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        return VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(title).font(.footnote.weight(.semibold))
                Spacer(minLength: 8)
                if let subtitle {
                    Text(subtitle).font(.caption).foregroundStyle(Theme.muted)
                }
            }
            Group {
                if secure {
                    SecureField(placeholder, text: text)
                } else {
                    TextField(placeholder, text: text)
                }
            }
            .font(.body.monospaced())
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .textContentType(.oneTimeCode)
            .focused($focusedField, equals: field)
            .disabled(busy)
            .padding(.horizontal, 12).padding(.vertical, 11)
            .background(Theme.inset, in: shape)
            .overlay(shape.strokeBorder(isError ? Theme.danger.opacity(0.75) : Theme.hairline, lineWidth: isError ? 1 : 0.5))
            if let note {
                Text(note.text)
                    .font(.caption)
                    .foregroundStyle(note.isError ? Theme.danger : Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func setFieldProgrammatically(_ field: FeishuCredentialField, to value: String) {
        switch field {
        case .appId:
            guard appID != value else { return }
            programmatic[.appId] = value
            appID = value
        case .appSecret:
            guard secret != value else { return }
            programmatic[.appSecret] = value
            secret = value
        }
    }

    private func consumeProgrammatic(_ field: FeishuCredentialField, value: String) -> Bool {
        if programmatic[field] == value {
            programmatic.removeValue(forKey: field)
            return true
        }
        programmatic.removeValue(forKey: field)
        return false
    }

    private func handleChange(field: FeishuCredentialField, old: String, new: String) {
        if CredentialShapes.isPasteLikeChange(old: old, new: new),
           let kind = CredentialShapes.feishuKind(new),
           kind != field {
            setFieldProgrammatically(field, to: old)
            setFieldProgrammatically(kind, to: new.trimmingCharacters(in: .whitespacesAndNewlines))
            let targetLabel = kind == .appId ? "App ID" : "App Secret"
            notes = [kind: FeishuFieldNoteIOS(text: "这是 \(targetLabel)，已移到这里", isError: false)]
            focusedField = kind
            return
        }
        if notes[field] != nil {
            notes.removeValue(forKey: field)
        }
    }

    private func submit() {
        guard !busy, !botID.isEmpty else { return }
        let appProblem = CredentialShapes.feishuProblem(.appId, appID)
        let secretProblem = CredentialShapes.feishuProblem(.appSecret, secret)
        var found: [FeishuCredentialField: FeishuFieldNoteIOS] = [:]
        if let appProblem { found[.appId] = FeishuFieldNoteIOS(text: appProblem, isError: true) }
        if let secretProblem { found[.appSecret] = FeishuFieldNoteIOS(text: secretProblem, isError: true) }
        notes = found
        if appProblem != nil || secretProblem != nil {
            focusedField = appProblem != nil ? .appId : .appSecret
            return
        }
        busy = true; errorText = nil
        let trimmedID = appID.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedSecret = secret.trimmingCharacters(in: .whitespacesAndNewlines)
        Task {
            defer { busy = false }
            do {
                _ = try await workspace.saveFeishuApp(appID: trimmedID, secret: trimmedSecret, brand: brand, botID: botID)
                await workspace.refresh()
                close()
            } catch {
                let text = coreMessage(error)
                if let field = CredentialShapes.feishuErrorField(text) {
                    notes = [field: FeishuFieldNoteIOS(text: text, isError: true)]
                    focusedField = field
                } else {
                    errorText = text
                }
                await workspace.refresh()
            }
        }
    }
}

/// 主人授权二维码（CIQRCodeGenerator）。
struct FeishuQRView: View {
    let text: String
    var size: CGFloat = 160

    var body: some View {
        Group {
            if let image = Self.qrImage(text) {
                Image(uiImage: image).interpolation(.none).resizable().frame(width: size, height: size)
                    .padding(10)
                    .background(.white, in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous).strokeBorder(Theme.hairline, lineWidth: 0.5))
            } else {
                Text("二维码生成失败").font(.footnote).foregroundStyle(Theme.muted)
                    .frame(width: size, height: size).background(Theme.inset, in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
            }
        }
    }

    private static func qrImage(_ text: String) -> UIImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "M"
        guard let scaled = filter.outputImage?.transformed(by: CGAffineTransform(scaleX: 8, y: 8)) else { return nil }
        let context = CIContext()
        guard let cgImage = context.createCGImage(scaled, from: scaled.extent) else { return nil }
        return UIImage(cgImage: cgImage)
    }
}
