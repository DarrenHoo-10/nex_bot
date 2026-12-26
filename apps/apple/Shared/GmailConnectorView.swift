import SwiftUI
import NexClientKit

struct GmailMark: View {
    var size: CGFloat = 44
    var body: some View {
        Image("Gmail").resizable().scaledToFit().padding(size * 0.14)
            .frame(width: size, height: size).background(.white, in: RoundedRectangle(cornerRadius: size * 0.25))
            .overlay(RoundedRectangle(cornerRadius: size * 0.25).strokeBorder(Theme.border)).accessibilityHidden(true)
    }
}

/// The catalog row. While no mailbox is linked it offers Connect directly; the row itself
/// still opens the details. Leaving the catalog cancels a pending attempt, like the details page.
@MainActor
struct GmailCatalogButton: View {
    let workspace: WorkspaceStore
    let open: () -> Void
    @Environment(\.openURL) private var openURL
    @Environment(\.scenePhase) private var scenePhase
    @State private var authorization: ConnectorAuthorization

    init(workspace: WorkspaceStore, open: @escaping () -> Void) {
        #if DEBUG
        self.init(workspace: workspace, open: open, authorization: ConnectorAuthorization(workspace: workspace, allowLoopbackFixture: true))
        #else
        self.init(workspace: workspace, open: open, authorization: ConnectorAuthorization(workspace: workspace))
        #endif
    }
    /// Lets render fixtures start from an attempt that is already in flight.
    init(workspace: WorkspaceStore, open: @escaping () -> Void, authorization: ConnectorAuthorization) {
        self.workspace = workspace; self.open = open
        _authorization = State(initialValue: authorization)
    }
    private var accounts: [ConnectorView] { workspace.state?.connectors.filter(\.isGmail) ?? [] }
    private var available: Bool { workspace.state?.gmailAvailable == true }
    private var direct: Bool { accounts.isEmpty && available }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            ConnectorCatalogRow(
                name: "Gmail",
                description: "搜索和读取邮件",
                connected: !accounts.isEmpty,
                status: .accounts(accounts, available: available),
                count: accounts.isEmpty ? nil : "\(accounts.count) 个账户",
                accessibilityID: "gmail-catalog",
                open: open,
                mark: { GmailMark(size: 40) },
                trailing: {
                    if direct {
                        if authorization.authorizationURL == nil {
                            connectButton
                        }
                    } else if !available {
                        ConnectorStatusPill(text: "暂不可用", status: ConnectorCatalogStatus(label: "暂不可用"))
                    }
                }
            )
            if direct && (authorization.authorizationURL != nil || authorization.error != nil) {
                status
                    .padding(.leading, 66)
                    .padding(.trailing, 14)
                    .padding(.bottom, 12)
            }
        }
        .task(id: "\(authorization.attempt?.id ?? "")-\(scenePhase == .active)") {
            if scenePhase == .active { await authorization.waitForCompletion() }
        }
        .onDisappear { authorization.cancel() }
    }

    private var connectButton: some View {
        ConnectorConnectPill(title: authorization.starting ? "准备中…" : "连接", busy: authorization.starting, disabled: authorization.busy) {
            Task { if let url = await authorization.start() { launch(url) } }
        }
        .accessibilityIdentifier("gmail-catalog-connect")
    }

    @ViewBuilder private var status: some View {
        if let url = authorization.authorizationURL {
            let waiting = HStack(spacing: 8) { ProgressView().controlSize(.small); Text("等待 Google 授权").lineLimit(1).fixedSize() }
            let actions = HStack(spacing: 14) {
                Button("继续授权") { launch(url) }
                Button("取消连接") { authorization.cancel() }
            }
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 14) { waiting; Spacer(minLength: 8); actions }
                VStack(alignment: .leading, spacing: 8) { waiting; actions }
            }
            .font(.caption).buttonStyle(.borderless)
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.inset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .accessibilityIdentifier("gmail-catalog-authorizing")
        } else if let message = authorization.error {
            Text(message).font(Theme.font(12)).foregroundStyle(Theme.danger)
                .accessibilityIdentifier("gmail-catalog-feedback")
        }
    }

    private func launch(_ url: URL) { openURL(url) { accepted in if !accepted { authorization.failedToOpenBrowser() } } }
}

/// Shared native page: every mailbox of the provider is available to every assistant.
@MainActor
struct GmailConnectorView: View {
    let workspace: WorkspaceStore
    var back: (() -> Void)?
    @Environment(\.openURL) private var openURL
    @Environment(\.scenePhase) private var scenePhase
    @State private var authorization: ConnectorAuthorization
    @State private var removing: String?
    @State private var busy = false
    @State private var toolsOpen = false
    @State private var feedback: String?
    @State private var failed = false

    init(workspace: WorkspaceStore, back: (() -> Void)? = nil) {
        self.workspace = workspace; self.back = back
        #if DEBUG
        _authorization = State(initialValue: ConnectorAuthorization(workspace: workspace, allowLoopbackFixture: true))
        #else
        _authorization = State(initialValue: ConnectorAuthorization(workspace: workspace))
        #endif
    }
    private var accounts: [ConnectorView] { workspace.state?.connectors.filter(\.isGmail) ?? [] }
    private var available: Bool { workspace.state?.gmailAvailable == true }
    private var locked: Bool { busy || authorization.busy }
    private var names: [String] { accounts.first?.tools.map(\.name) ?? GmailTools.names }
    private var usable: Set<String> { available ? Set(accounts.filter(\.isReady).flatMap { $0.tools.map(\.name) }) : [] }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 28) {
                if let back { Button(action: back) { Label("连接器", systemImage: "chevron.left") }.buttonStyle(.plain).foregroundStyle(Theme.muted) }
                VStack(alignment: .leading, spacing: 18) {
                    HStack(spacing: 18) {
                        GmailMark(size: 68)
                        VStack(alignment: .leading, spacing: 5) {
                            Text("Gmail").font(Theme.font(26, weight: .semibold))
                            Text("Google").font(Theme.font(13)).foregroundStyle(Theme.muted)
                        }
                    }
                    Text("搜索、读取邮件与会话。").font(Theme.font(15)).foregroundStyle(Theme.muted)
                }
                if let message = authorization.error ?? feedback {
                    Text(message).font(Theme.font(13)).foregroundStyle(authorization.error != nil || failed ? Theme.danger : Theme.muted)
                        .accessibilityIdentifier("gmail-feedback")
                }
                section("账户") {
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(accounts) { account in
                            if account.id != accounts.first?.id { Divider().overlay(Theme.border) }
                            accountRow(account).padding(20)
                        }
                        authorizationControls.padding(20).padding(.top, accounts.isEmpty ? 0 : -12)
                    }.gmailSurface()
                }
                section("工具") {
                    DisclosureGroup(isExpanded: $toolsOpen) {
                        VStack(spacing: 0) {
                            ForEach(names, id: \.self) { name in
                                Divider().overlay(Theme.border)
                                HStack {
                                    VStack(alignment: .leading, spacing: 5) {
                                        Text(GmailTools.label(name)).font(Theme.font(14))
                                        Text(GmailTools.detail(name)).font(Theme.font(12)).foregroundStyle(Theme.muted)
                                    }
                                    Spacer(minLength: 8)
                                    if usable.contains(name) { Image(systemName: "checkmark").foregroundStyle(Theme.success) }
                                }.padding(.vertical, 14)
                            }
                        }.padding(.top, 10)
                    } label: {
                        Text(accounts.isEmpty ? "\(names.count) 个工具" : "可用 \(usable.count)/\(names.count) 个").font(Theme.font(14))
                    }.tint(Theme.muted).padding(20).gmailSurface().accessibilityIdentifier("gmail-tools")
                }
                section("应用  1") {
                    HStack(spacing: 14) {
                        Image(systemName: "powerplug").foregroundStyle(Theme.muted)
                        VStack(alignment: .leading, spacing: 5) {
                            Text("Gmail").font(Theme.font(14))
                            Text("连接器").font(Theme.font(12)).foregroundStyle(Theme.muted)
                        }
                        Spacer()
                    }.padding(20).gmailSurface()
                }
                section("信息") {
                    VStack(spacing: 18) {
                        information("服务提供方", "Google")
                        information("访问权限", "只读")
                        information("类别", "邮件")
                    }.padding(20).gmailSurface()
                }
            }.foregroundStyle(Theme.foreground).padding(.bottom, 28)
            #if os(iOS)
            .padding(.horizontal, 20).padding(.top, 20)
            #endif
        }
        .navigationTitle("Gmail")
        #if os(iOS)
        .navigationBarTitleDisplayMode(.inline)
        #endif
        .background(Theme.background)
        .task(id: "\(authorization.attempt?.id ?? "")-\(scenePhase == .active)") {
            if scenePhase == .active { await authorization.waitForCompletion() }
        }
        .onDisappear { authorization.cancel() }
        .onChange(of: authorization.connectedID) { _, id in if id != nil { failed = false; feedback = "Gmail 已连接" } }
        .confirmationDialog("断开此邮箱？", isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }), titleVisibility: .visible) {
            if let id = removing { Button("确认断开", role: .destructive) { perform { try await workspace.disconnectGmail(id) } } }
            Button("取消", role: .cancel) { removing = nil }
        }
    }

    private func section<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title).font(Theme.font(13)).foregroundStyle(Theme.muted).padding(.leading, 18)
            content()
        }
    }
    private func information(_ label: String, _ value: String) -> some View {
        HStack { Text(label); Spacer(); Text(value).foregroundStyle(Theme.muted) }.font(Theme.font(13))
    }
    private func accountRow(_ account: ConnectorView) -> some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Text(account.account ?? account.name).font(Theme.font(14)).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
                Text(available ? account.statusChip : "暂不可用").font(Theme.font(12)).foregroundStyle(available && account.isReady ? Theme.success : Theme.muted).fixedSize()
                Menu {
                    Button("测试连接") { perform { _ = try await workspace.testConnector(account.id); return "连接成功" } }.disabled(!available || !account.hasToken)
                    Button(account.enabled ? "停用" : "启用") { perform { try await workspace.setConnectorEnabled(account.id, enabled: !account.enabled); return nil } }
                    Button("重新授权") { connect(account.id) }.disabled(!available)
                    Divider()
                    Button("断开连接", role: .destructive) { removing = account.id }
                } label: { Image(systemName: "ellipsis").frame(width: 24, height: 24).contentShape(Rectangle()) }
                    #if os(macOS)
                    .menuStyle(.borderlessButton).menuIndicator(.hidden)
                    #endif
                    .fixedSize().disabled(locked).accessibilityLabel("管理 \(account.account ?? account.name) 账户")
            }
            if let error = account.error { Text(error).font(Theme.font(12)).foregroundStyle(Theme.danger) }
            if !account.hasToken { Button("重新授权") { connect(account.id) }.disabled(locked || !available) }
        }.accessibilityIdentifier("gmail-account-\(account.id)")
    }
    @ViewBuilder private var authorizationControls: some View {
        if let url = authorization.authorizationURL {
            VStack(alignment: .leading, spacing: 12) {
                HStack(spacing: 8) { ProgressView().controlSize(.small); Text("等待 Google 授权").font(Theme.font(13)) }
                HStack(spacing: 18) {
                    Button("继续授权") { launch(url) }
                    Button("取消连接") { authorization.cancel() }
                }.font(Theme.font(13)).buttonStyle(.borderless)
            }
        } else {
            Button { connect() } label: {
                HStack(spacing: 8) {
                    if authorization.starting { ProgressView().controlSize(.small) }
                    else if !accounts.isEmpty { Image(systemName: "plus") }
                    Text(authorization.starting ? "准备连接…" : accounts.isEmpty ? "连接 Gmail" : "添加其他账户")
                }.font(Theme.font(14))
            }.buttonStyle(.borderless).foregroundStyle(accounts.isEmpty ? Theme.brand : Theme.muted).disabled(locked || !available)
            if !available { Text("暂时无法连接").font(Theme.font(12)).foregroundStyle(Theme.muted).padding(.top, 8) }
        }
    }
    private func connect(_ id: String? = nil) {
        feedback = nil
        Task { if let url = await authorization.start(connectorID: id) { launch(url) } }
    }
    private func launch(_ url: URL) { openURL(url) { accepted in if !accepted { authorization.failedToOpenBrowser() } } }
    private func perform(_ work: @escaping @MainActor () async throws -> String?) {
        guard !busy else { return }
        busy = true; feedback = nil
        Task {
            defer { busy = false }
            do { feedback = try await work(); failed = false }
            catch { feedback = CoreError.wrap(error).message; failed = true; await workspace.refresh() }
        }
    }
}

private extension View {
    func gmailSurface() -> some View {
        frame(maxWidth: .infinity, alignment: .leading).background(Theme.card, in: RoundedRectangle(cornerRadius: 18))
            .overlay(RoundedRectangle(cornerRadius: 18).strokeBorder(Theme.border))
    }
}
