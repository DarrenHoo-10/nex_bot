import SwiftUI
import NexClientKit

/// Level 1 Settings screen: a clean grouped list of settings categories that push into their detail pages.
struct SettingsView: View {
    let model: AppModel
    let workspace: WorkspaceStore
    @Environment(Navigation.self) private var nav

    var body: some View {
        let categories = SettingsCategory.allCases.filter { $0 != .stats }
        ScrollView {
            VStack(spacing: 0) {
                ForEach(Array(categories.enumerated()), id: \.element) { index, item in
                    Button { nav.openSettings(item) } label: {
                        HStack(spacing: 12) {
                            Image(systemName: item.icon)
                                .font(.system(size: 15, weight: .medium))
                                .foregroundStyle(Theme.foreground)
                                .frame(width: 32, height: 32).hitSlop()
                                .background(Theme.inset, in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
                            Text(item.rawValue)
                                .font(.body)
                                .foregroundStyle(Theme.foreground)
                            Spacer(minLength: 0)
                            Image(systemName: "chevron.right")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(Theme.muted)
                        }
                        .padding(.horizontal, 14).padding(.vertical, 12)
                        .contentShape(Rectangle())
                    }
                    .iosTonePress(.row)
                    if index < categories.count - 1 {
                        Divider().overlay(Theme.hairline).padding(.leading, 58)
                    }
                }
            }
            .cardStyle()
            .padding(.horizontal, 16).padding(.top, 14).padding(.bottom, 32)
        }
        .background(Theme.canvas)
        .navigationTitle("设置")
        .navigationBarTitleDisplayMode(.inline)
        .toolbarRole(.editor)
        .toolbarBackground(Theme.canvas, for: .navigationBar)
    }
}

/// Level 2 Settings screen: renders a single chosen category with native Back navigation to the Settings index.
struct SettingsDetailView: View {
    let model: AppModel
    let workspace: WorkspaceStore
    let agents: CliAgentsModel
    let category: SettingsCategory
    @Environment(Navigation.self) private var nav
    @AppStorage(AppAppearance.storageKey) private var appearanceRaw = AppAppearance.system.rawValue
    @AppStorage(ComposerCompanionsPref.key) private var companionsRaw = "1"
    @State private var confirmLogout = false
    @State private var confirmDelete = false
    @State private var deleting = false
    @State private var revoking: ClientSession?
    @State private var errorText: String?
    @State private var methodsRefresh = 0
    @State private var statsEndNonce = 0
    @State private var sessionsLoaded = false
    @State private var sessionsFailed = false
    @State private var modelForm: ModelForm

    init(model: AppModel, workspace: WorkspaceStore, agents: CliAgentsModel, category: SettingsCategory) {
        self.model = model; self.workspace = workspace; self.agents = agents; self.category = category
        _modelForm = State(initialValue: ModelForm(config: workspace.state?.config))
    }

    var body: some View {
        Group {
            if category == .stats {
                AgentStatsView(client: workspace.client, devices: [], scrollToEndNonce: statsEndNonce)
                    .onDebugUI { cmd, _ in if cmd == "s-bottom" { statsEndNonce += 1 } }
            } else {
                settingsScroll
                    .refreshable {
                        if category == .account { methodsRefresh += 1; await load() }
                        await workspace.refresh()
                    }
            }
        }
        .background(Theme.canvas)
        .navigationTitle(category.rawValue)
        .toolbar(.visible, for: .navigationBar)
        .navigationBarBackButtonHidden(returnsToLibrary)
        .toolbar {
            if returnsToLibrary {
                ToolbarItem(placement: .topBarLeading) {
                    Button { if nav.path.last == .settingsCategory(.library) { nav.path.removeLast() } } label: {
                        Label("返回知识库", systemImage: "chevron.left").labelStyle(.titleAndIcon)
                    }
                }
            }
        }
        .navigationBarTitleDisplayMode(.inline)
        .toolbarRole(.editor)
        .toolbarBackground(Theme.canvas, for: .navigationBar)
        .onAppear {
            workspace.setResourceVisible("settings", category == .connectors || category == .devices)
        }
        .onDisappear { workspace.setResourceVisible("settings", false) }
        .task { if category == .account { await load() } }
        .errorAlert($errorText)
        .onDebugUI { cmd, _ in if cmd == "settingslogout" { confirmLogout = true } }
        .sheet(isPresented: $confirmLogout) { LogoutConfirmationSheet(model: model, isPresented: $confirmLogout) }
    }

    private var returnsToLibrary: Bool {
        category == .library && nav.path.dropLast().last == .library
    }

    private var settingsScroll: some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    switch category {
                    case .general: general
                    case .notifications: NotificationSettingsView(workspace: workspace)
                    case .account: account
                    case .model: SettingsModelView(workspace: workspace, form: modelForm)
                    case .library: SettingsMemoryView(workspace: workspace)
                    case .team: AgentTeamSettingsView(workspace: workspace, onSessionsChanged: { await agents.refresh() })
                    case .stats: EmptyView() // Owns its scroll view and refresh action.
                    case .connectors: ConnectorsView(workspace: workspace)
                    case .secrets: SecretsManagementView(workspace: workspace, focusItemID: nav.secretFocusItemID, focusNonce: nav.secretFocusNonce)
                    case .devices: DevicesView(workspace: workspace)
                    case .about: AboutSettingsView(workspace: workspace)
                    }
                }
                .padding(.horizontal, 16).padding(.top, 14).padding(.bottom, 32)
                .frame(maxWidth: .infinity, alignment: .leading)
                Color.clear.frame(height: 1).id("bottom")
            }
            .onDebugUI { cmd, _ in
                if cmd == "s-bottom" { proxy.scrollTo("bottom", anchor: .bottom) }
            }
        }
    }

    // MARK: General

    private var appearanceBinding: Binding<AppAppearance> {
        Binding(
            get: { AppAppearance(rawValue: appearanceRaw) ?? .system },
            set: { appearanceRaw = $0.rawValue }
        )
    }

    private var companionsBinding: Binding<Bool> {
        Binding(
            get: { ComposerCompanionsPref.isEnabled(raw: companionsRaw) },
            set: { companionsRaw = $0 ? "1" : "0" }
        )
    }

    private var general: some View {
        VStack(alignment: .leading, spacing: 20) {
            VStack(alignment: .leading, spacing: 8) {
                Text("外观与界面")
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 4)
                VStack(spacing: 0) {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("外观")
                            .font(.body)
                            .foregroundStyle(Theme.foreground)
                        IOSToneSegmentedControl(
                            items: AppAppearance.allCases,
                            selection: appearanceBinding,
                            label: \.label
                        )
                        .accessibilityLabel("外观")
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)

                    Divider().overlay(Theme.hairline).padding(.leading, 16)

                    LibraryFontSetting()
                        .padding(.horizontal, 16).padding(.vertical, 12)
                    Divider().overlay(Theme.hairline).padding(.leading, 16)

                    Toggle(isOn: companionsBinding) {
                        HStack(spacing: 10) {
                            Text("输入框桌宠")
                                .font(.body)
                                .foregroundStyle(Theme.foreground)
                            CompanionsMiniPreview(size: 18)
                        }
                    }
                    .tint(Theme.nexAgentAccent)
                    .padding(.horizontal, 16)
                    .padding(.vertical, 11)
                }
                .cardStyle()
            }

            VStack(alignment: .leading, spacing: 8) {
                Text("工作区与通知")
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 4)
                VStack(spacing: 0) {
                    if workspace.state?.todoSummary != nil {
                        HStack(spacing: 12) {
                            VStack(alignment: .leading, spacing: 2) {
                                Text("今日待办")
                                    .font(.body)
                                    .foregroundStyle(Theme.foreground)
                                Text("每天首次打开时显示")
                                    .font(.caption)
                                    .foregroundStyle(Theme.muted)
                            }
                            Spacer(minLength: 8)
                            DailyPanelToggle(workspace: workspace, inSettings: false, labelHidden: true)
                                .tint(Theme.nexAgentAccent)
                        }
                        .padding(.horizontal, 16)
                        .padding(.vertical, 11)

                        Divider().overlay(Theme.hairline).padding(.leading, 16)
                    }

                    NotificationSettingsEntryRow(showIcon: false) {
                        nav.openSettings(.notifications)
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 13)
                }
                .cardStyle()
            }
        }
    }

    // MARK: Account

    private var account: some View {
        VStack(alignment: .leading, spacing: 20) {
            VStack(spacing: 0) {
                HStack(spacing: 12) {
                    EditUserAvatarButton(workspace: workspace)
                    EditableNicknameView(
                        workspace: workspace,
                        font: .body.weight(.semibold),
                        showQuotaWhenIdle: true
                    )
                    Spacer(minLength: 8)
                    Button { confirmLogout = true } label: {
                        Text("退出登录")
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .padding(.horizontal, 13)
                            .frame(minHeight: 32)
                            .background(Theme.secondary, in: Capsule())
                            .contentShape(Capsule())
                    }
                    .iosTonePress(.row)
                }
                .padding(.vertical, 14)
                Divider().overlay(Theme.hairline)
                FactRow(title: "本次登录有效期", value: model.credential.map { Self.date(Date(timeIntervalSince1970: $0.expiresAt / 1000)) } ?? "—")
            }
            .padding(.horizontal, 16)
            .cardStyle()

            AccountMethodsSection(workspace: workspace, refresh: methodsRefresh).id(ObjectIdentifier(workspace))

            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("登录设备")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(Theme.muted)
                    Spacer()
                    if sessionsLoaded {
                        Text("\(activeSessions.count) / \(workspace.maxClientSessions)")
                            .font(.caption.monospacedDigit())
                            .foregroundStyle(Theme.muted)
                    }
                }
                .padding(.horizontal, 4)

                if !activeSessions.isEmpty {
                    VStack(spacing: 0) {
                        ForEach(Array(activeSessions.enumerated()), id: \.element.id) { index, session in
                            if index > 0 {
                                Divider().overlay(Theme.hairline).padding(.leading, 62).padding(.trailing, 14)
                            }
                            sessionRow(session)
                        }
                    }
                    .cardStyle()
                }

                if sessionsFailed { Text("登录设备暂时无法加载，请稍后重新打开设置。").font(.footnote).foregroundStyle(Theme.muted).padding(.horizontal, 4) }
                else if !sessionsLoaded { Text("正在加载登录设备…").font(.footnote).foregroundStyle(Theme.muted).padding(.horizontal, 4) }
                else if activeSessions.filter({ $0.sessionID != workspace.currentSessionID }).isEmpty { Text("暂无其他有效登录。").font(.footnote).foregroundStyle(Theme.muted).padding(.horizontal, 4) }
            }
            .iosToneConfirmSheet(
                item: $revoking,
                title: { _ in "撤销该设备的登录？" },
                confirmTitle: { "撤销「\($0.name)」" },
                destructive: true,
                onConfirm: { session in
                    Task {
                        do { try await workspace.revokeSession(session.sessionID) }
                        catch { errorText = coreMessage(error) }
                    }
                }
            )
            Button(deleting ? "正在注销…" : "注销账号") { confirmDelete = true }
                .buttonStyle(PillButtonStyle(danger: true)).disabled(deleting)
                .padding(.top, 12)
        }
        .iosToneConfirmSheet(
            isPresented: $confirmDelete,
            title: "注销账号",
            message: "注销后账号立即失效，所有数据将被删除且无法恢复。",
            confirmTitle: "注销",
            destructive: true,
            onConfirm: deleteAccount
        )
    }

    /// Success replaces the whole connected UI with the login screen; Core's refusal (the owner account) is shown.
    private func deleteAccount() {
        deleting = true
        Task {
            do { try await model.deleteAccount() } catch { errorText = coreMessage(error) }
            deleting = false
        }
    }

    /// Sessions that are not revoked and have not expired, current device first.
    private var activeSessions: [ClientSession] {
        workspace.sessions
            .filter { $0.row.double("revoked_at") == nil && ($0.expiresAt.map { $0 > Date() } ?? true) }
            .sorted { lhs, rhs in
                let lc = lhs.sessionID == workspace.currentSessionID
                let rc = rhs.sessionID == workspace.currentSessionID
                if lc != rc { return lc }
                return (lhs.expiresAt ?? .distantPast) > (rhs.expiresAt ?? .distantPast)
            }
    }

    private static func deviceSymbol(_ name: String) -> String {
        let lower = name.lowercased()
        if lower.range(of: #"\b(android|iphone|ipad|ios|mobile|phone|pixel|huawei|xiaomi|redmi|honor|oppo|vivo|oneplus|samsung)\b|手机"#, options: .regularExpression) != nil {
            return "iphone"
        }
        if lower.range(of: #"\b(browser|chrome|safari|firefox|edge|web)\b|浏览器"#, options: .regularExpression) != nil {
            return "globe"
        }
        return "laptopcomputer"
    }

    private func sessionRow(_ session: ClientSession) -> some View {
        let current = session.sessionID == workspace.currentSessionID
        return HStack(spacing: 12) {
            Image(systemName: Self.deviceSymbol(session.name))
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(current ? Theme.foreground : Theme.muted)
                .frame(width: 36, height: 36)
                .background(Theme.inset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(session.name.isEmpty ? "未命名设备" : session.name)
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    if current {
                        Text("当前设备")
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(Theme.success)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2)
                            .background(Theme.successSoft, in: Capsule())
                            .fixedSize()
                    }
                }
                if let end = session.expiresAt {
                    Text("到期时间：\(Self.date(end))")
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if !current {
                Button { revoking = session } label: {
                    Text("撤销登录")
                        .font(Theme.font(12, weight: .medium))
                        .foregroundStyle(Theme.danger)
                        .padding(.horizontal, 11)
                        .frame(minHeight: 30)
                        .background(Theme.danger.opacity(0.10), in: Capsule())
                        .overlay(Capsule().strokeBorder(Theme.danger.opacity(0.28), lineWidth: 0.5))
                        .contentShape(Capsule())
                }
                .fixedSize()
                .iosTonePress(.row)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
    }

    // MARK: Pieces

    private static func date(_ date: Date) -> String { date.formatted(Date.FormatStyle(date: .abbreviated, time: .shortened).locale(Locale(identifier: "zh_CN"))) }

    private func load() async {
        do { try await workspace.loadSessions(); sessionsLoaded = true; sessionsFailed = false }
        catch { sessionsFailed = true }
    }
}
