import SwiftUI
import NexClientKit

/// Global settings, laid out like the web UI: category list on the left, one category on the right.
/// Every category stays mounted while hidden so unsaved drafts survive switching.
struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @Environment(UIState.self) private var ui
    @Environment(LocalDeviceController.self) private var device
    @Environment(\.dismissWindow) private var dismissWindow
    @AppStorage(SettingsCategory.storageKey) private var category = SettingsCategory.general
    @State private var confirmingLogout = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("设置").font(Theme.font(28, weight: .semibold))
            HStack(alignment: .top, spacing: 44) {
                VStack(spacing: 4) {
                    ForEach(SettingsCategory.allCases, id: \.self) { item in
                        SettingsNavItem(item: item, selected: category == item) { category = item }
                    }
                }
                .toneGlideContainer(fill: Theme.hoverLens, cornerRadius: ToneRadius.md, border: Theme.hoverLensEdge)
                .frame(width: 192)
                ZStack(alignment: .topLeading) {
                    pane(.general) { scroll { GeneralPane(workspace: model.workspace) } }
                    pane(.account) { scroll { AccountPane(active: category == .account) { confirmingLogout = true } } }
                    if let ws = model.workspace {
                        pane(.model) { scroll { SettingsModelPane(workspace: ws, active: category == .model) } }
                        pane(.library) { scroll { SettingsMemoryPane(workspace: ws, active: category == .library) } }
                        pane(.team) {
                            scroll {
                                AgentTeamSettingsView(
                                    workspace: ws,
                                    active: category == .team,
                                    onSessionsChanged: { [ui] in await ui.activeAgents?.refresh() }
                                )
                            }
                        }
                        pane(.stats) {
                            AgentStatsView(
                                client: ws.client, devices: [], active: category == .stats,
                                focusDate: ui.statsFocusDate, focusNonce: ui.statsFocusNonce,
                                onFocusConsumed: { [ui] nonce in
                                    if nonce == ui.statsFocusNonce { ui.statsFocusDate = nil }
                                }
                            )
                            .id(ui.settingsTick)
                        }
                        pane(.connectors) { SettingsConnectorsPane(workspace: ws) }
                        pane(.secrets) { scroll { SecretsManagementView(workspace: ws, active: category == .secrets, focusItemID: ui.secretFocusItemID, focusNonce: ui.secretFocusNonce) } }
                        pane(.devices) { SettingsDevicesPane(workspace: ws) }
                        pane(.about) { scroll { AboutSettingsPane(workspace: ws) } }
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            }
            .padding(.top, 24)
        }
        .padding(.horizontal, 36).padding(.top, 28)
        .frame(minWidth: 820, idealWidth: 1020, minHeight: 600, idealHeight: 760, alignment: .topLeading)
        .background(Theme.background)
        .onChange(of: category, initial: true) { _, category in
            model.workspace?.setResourceVisible("settings", category == .connectors || category == .devices)
        }
        .onAppear {
            if let raw = UserDefaults.standard.string(forKey: SettingsCategory.storageKey),
               SettingsCategory(rawValue: raw) == nil {
                category = ["长期记忆", "记忆", "memory"].contains(raw) ? .library : .general
            }
            if model.workspace == nil { dismissWindow(id: "settings") }
        }
        .onChange(of: model.workspace == nil) { _, loggedOut in
            if loggedOut { dismissWindow(id: "settings") }
        }
        .onDisappear { model.workspace?.setResourceVisible("settings", false) }
        .logoutConfirmation(isPresented: $confirmingLogout) {
            AppUpdater.shared.stop()
            let stopResult = await device.stop(revoke: true)
            guard stopResult.verified else {
                return stopResult.error ?? "部分后台任务未能确认停止，请重试退出登录"
            }
            guard stopResult.revoked != false else {
                return stopResult.error ?? "本机后台已停止，但远端设备撤销尚未确认，请联网后重试或手动撤销"
            }
            FloatingPanelController.shared.close()
            ui.openTopics.removeAll()
            await model.logout()
            return model.workspace == nil ? nil : "退出未完成，请重试"
        }
    }

    private func scroll<C: View>(@ViewBuilder _ content: () -> C) -> some View {
        let inner = content()
        return ScrollViewReader { proxy in
            ScrollView { VStack(spacing: 0) { inner.padding(.bottom, 34).frame(maxWidth: .infinity, alignment: .leading); Color.clear.frame(height: 1).id("pane-end") } }
            #if DEBUG
            .onReceive(NotificationCenter.default.publisher(for: .mbDebug)) { note in
                guard let cmd = note.mbCommand, cmd.verb == "scroll" else { return }
                proxy.scrollTo("pane-end", anchor: .bottom)
            }
            #endif
        }
    }

    private func pane<C: View>(_ item: SettingsCategory, @ViewBuilder _ content: () -> C) -> some View {
        let shown = category == item
        return content()
            .opacity(shown ? 1 : 0).allowsHitTesting(shown).disabled(!shown).accessibilityHidden(!shown)
            .zIndex(shown ? 1 : 0)
    }
}

/// "10/18 05:55", as in the web UI.
func stamp(_ date: Date) -> String {
    let f = DateFormatter(); f.dateFormat = "M/d HH:mm"; return f.string(from: date)
}

@MainActor func paneHeader(_ title: String, _ detail: String? = nil) -> some View {
    paneHeader(title, detail) { EmptyView() }
}

@MainActor func paneHeader<T: View>(_ title: String, _ detail: String? = nil, @ViewBuilder trailing: () -> T) -> some View {
    VStack(alignment: .leading, spacing: 8) {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 8) {
                Text(title).font(Theme.font(20, weight: .semibold))
                if let detail { Text(detail).font(Theme.font(12)).foregroundStyle(Theme.muted) }
            }
            Spacer()
            trailing()
        }
        Hairline().padding(.top, 14)
    }
}

@MainActor func infoRow(_ label: String, _ value: String, mono: Bool = false) -> some View {
    HStack(alignment: .firstTextBaseline, spacing: 0) {
        Text(label).font(Theme.font(12)).foregroundStyle(Theme.muted).frame(width: 136, alignment: .leading)
        Text(value).font(mono ? .system(size: 12, design: .monospaced) : Theme.font(12)).textSelection(.enabled)
        Spacer()
    }
}

private struct SettingsNavItem: View {
    let item: SettingsCategory
    let selected: Bool
    let action: () -> Void
    @State private var hovering = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: item.icon).font(.system(size: 13.5, weight: selected ? .semibold : .regular)).frame(width: 18)
                Text(item.rawValue).font(Theme.font(13, weight: selected ? .semibold : .regular))
                Spacer()
            }
            .foregroundStyle(selected ? Theme.foreground : (hovering ? Theme.foreground : Theme.muted))
            .padding(.horizontal, 12).frame(height: 40)
            .background {
                if selected {
                    shape.fill(Color.clear).raisedSurface(shape, fill: Theme.selectedRow)
                }
            }
            .animation(ToneAnimation.standard(reduceMotion: reduceMotion), value: selected)
            .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.row))
        .onHover { hovering = $0 }
        .toneGlideItem(id: item, suppressed: selected)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

private struct OutlineButton: View {
    let title: String
    var danger = false
    let action: () -> Void
    @State private var hovering = false
    var body: some View {
        Button(action: action) {
            Text(title).font(Theme.font(12, weight: .medium))
                .foregroundStyle(danger ? (hovering ? Theme.onDanger : Theme.danger) : Theme.foreground)
                .padding(.horizontal, 14).frame(height: 34)
                .background(danger && hovering ? Theme.danger : (hovering ? Theme.wash : Theme.card), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(danger && hovering ? Theme.danger : Theme.borderStrong))
                .contentShape(Rectangle())
        }
        .plainActionFeedback()
        .onHover { hovering = $0 }
    }
}

private struct GeneralPane: View {
    let workspace: WorkspaceStore?
    @Environment(UIState.self) private var ui
    @AppStorage(AppAppearance.storageKey) private var appearanceRaw = AppAppearance.system.rawValue
    @AppStorage(ComposerCompanionsPref.key) private var companionsRaw = "1"
    @AppStorage(CliAgentsModel.notifyDefault) private var cliNotifyRaw = "0"

    private var currentAppearance: AppAppearance {
        AppAppearance(rawValue: appearanceRaw) ?? .system
    }

    private var companionsBinding: Binding<Bool> {
        Binding(
            get: { ComposerCompanionsPref.isEnabled(raw: companionsRaw) },
            set: { companionsRaw = $0 ? "1" : "0" }
        )
    }

    private var notificationsBinding: Binding<Bool> {
        Binding(
            get: { ui.activeAgents?.notificationsOn ?? (cliNotifyRaw == "1") },
            set: { next in
                Task {
                    let allowed = next ? await AgentNotifier.requestAuthorization() : false
                    if let agents = ui.activeAgents {
                        agents.setNotifications(allowed)
                    } else {
                        cliNotifyRaw = allowed ? "1" : "0"
                    }
                }
            }
        )
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            paneHeader("通用")

            VStack(alignment: .leading, spacing: 10) {
                Text("外观与界面").font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.muted)
                MBCard(padding: 0) {
                    VStack(spacing: 0) {
                        HStack(spacing: 12) {
                            Text("外观").font(Theme.font(13.5, weight: .medium)).foregroundStyle(Theme.foreground)
                            Spacer(minLength: 12)
                            ToneSegmentedControl(
                                options: AppAppearance.allCases,
                                selection: currentAppearance
                            ) { next in
                                appearanceRaw = next.rawValue
                            } label: { option, active in
                                Text(option.label)
                                    .font(Theme.font(12, weight: active ? .medium : .regular))
                                    .foregroundStyle(active ? Theme.foreground : Theme.muted)
                                    .padding(.horizontal, 10)
                                    .frame(height: 28)
                            }
                            .accessibilityLabel("外观")
                        }
                        .padding(.horizontal, 16)
                        .padding(.vertical, 12)

                        Hairline().padding(.leading, 16)

                        LibraryFontSetting()
                            .padding(.horizontal, 16).padding(.vertical, 12)
                        Hairline().padding(.leading, 16)

                        HStack(spacing: 12) {
                            Text("输入框桌宠").font(Theme.font(13.5, weight: .medium)).foregroundStyle(Theme.foreground)
                            Spacer(minLength: 12)
                            CompanionsMiniPreview(size: 22)
                            Toggle("输入框桌宠", isOn: companionsBinding)
                                .labelsHidden()
                                .toggleStyle(.switch)
                                .controlSize(.small)
                        }
                        .padding(.horizontal, 16)
                        .padding(.vertical, 13)
                    }
                }
            }

            if let workspace { FloatingSettingsSection(workspace: workspace) }

            VStack(alignment: .leading, spacing: 10) {
                Text("工作区与通知").font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.muted)
                MBCard(padding: 0) {
                    VStack(spacing: 0) {
                        if let workspace, workspace.state?.todoSummary != nil {
                            HStack(spacing: 12) {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text("今日待办").font(Theme.font(13.5, weight: .medium)).foregroundStyle(Theme.foreground)
                                    Text("每天首次打开时显示").font(Theme.font(11.5)).foregroundStyle(Theme.muted)
                                }
                                Spacer(minLength: 12)
                                DailyPanelToggle(workspace: workspace, inSettings: false, labelHidden: true)
                                    .toggleStyle(.switch)
                                    .controlSize(.small)
                            }
                            .padding(.horizontal, 16)
                            .padding(.vertical, 13)

                            Hairline().padding(.leading, 16)
                        }

                        HStack(spacing: 12) {
                            Text("会话通知").font(Theme.font(13.5, weight: .medium)).foregroundStyle(Theme.foreground)
                            Spacer(minLength: 12)
                            Toggle("会话通知", isOn: notificationsBinding)
                                .labelsHidden()
                                .toggleStyle(.switch)
                                .controlSize(.small)
                        }
                        .padding(.horizontal, 16)
                        .padding(.vertical, 13)
                    }
                }
            }
        }
    }
}

private struct AccountPane: View {
    @Environment(AppModel.self) private var model
    @Environment(LocalDeviceController.self) private var device
    let active: Bool
    let requestLogout: () -> Void
    @State private var confirmingDelete = false
    @State private var deleting = false
    @State private var deleteError: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            paneHeader("账号与登录设备")
            MBCard(padding: 20) {
                VStack(alignment: .leading, spacing: 16) {
                    HStack(spacing: 14) {
                        if let workspace = model.workspace { EditUserAvatarButton(workspace: workspace) }
                        VStack(alignment: .leading, spacing: 3) {
                            if let workspace = model.workspace {
                                EditableNicknameView(
                                    workspace: workspace,
                                    font: Theme.font(15, weight: .semibold),
                                    showQuotaWhenIdle: true,
                                    tapCount: 1
                                )
                            } else {
                                Text("NexorAI 用户").font(Theme.font(15, weight: .semibold))
                            }
                            if let credential = model.credential {
                                Text("本次登录有效期至 \(stamp(Date(timeIntervalSince1970: credential.expiresAt / 1000)))")
                                    .font(Theme.font(11.5)).foregroundStyle(Theme.muted)
                            }
                        }
                        Spacer()
                        OutlineButton(title: "退出登录", danger: true, action: requestLogout)
                    }
                }
            }
            if let workspace = model.workspace {
                if active { AccountMethodsSection(workspace: workspace).id(ObjectIdentifier(workspace)) }
                SessionsSection(workspace: workspace)
                VStack(alignment: .leading, spacing: 8) {
                    OutlineButton(title: deleting ? "正在注销…" : "注销账号", danger: true) { confirmingDelete = true }
                        .disabled(deleting)
                    if let deleteError { Text(deleteError).font(Theme.font(11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
                }
                .padding(.top, 8)
            }
        }
        .alert("注销账号", isPresented: $confirmingDelete) {
            Button("取消", role: .cancel) {}
            Button("注销", role: .destructive, action: deleteAccount)
        } message: {
            Text("注销后账号立即失效，所有数据将被删除且无法恢复。")
        }
    }

    /// Like 退出登录 once Core accepted: the login is cleared, then the updater and this Mac's executor stop.
    /// Core's refusal (the owner account) is shown under the button.
    private func deleteAccount() {
        deleting = true; deleteError = nil
        Task {
            do {
                try await model.deleteAccount()
                AppUpdater.shared.stop()
                await device.stop(revoke: false)
            } catch { deleteError = message(of: error) }
            deleting = false
        }
    }
}

private func sessionDeviceSymbol(_ name: String) -> String {
    let lower = name.lowercased()
    if lower.range(of: #"\b(android|iphone|ipad|ios|mobile|phone|pixel|huawei|xiaomi|redmi|honor|oppo|vivo|oneplus|samsung)\b|手机"#, options: .regularExpression) != nil {
        return "iphone"
    }
    if lower.range(of: #"\b(browser|chrome|safari|firefox|edge|web)\b|浏览器"#, options: .regularExpression) != nil {
        return "globe"
    }
    return "laptopcomputer"
}

private struct SessionsSection: View {
    let workspace: WorkspaceStore
    @State private var error: String?
    @State private var loaded = false
    @State private var loadFailed = false
    @State private var revoking: ClientSession?

    private var orderedSessions: [ClientSession] {
        let now = Date()
        return workspace.sessions
            .filter { $0.row.double("revoked_at") == nil && ($0.expiresAt ?? .distantFuture) > now }
            .sorted { lhs, rhs in
                let lc = lhs.sessionID == workspace.currentSessionID
                let rc = rhs.sessionID == workspace.currentSessionID
                if lc != rc { return lc }
                let lt = lhs.lastSeenAt ?? lhs.expiresAt ?? .distantPast
                let rt = rhs.lastSeenAt ?? rhs.expiresAt ?? .distantPast
                return lt > rt
            }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("登录设备").font(Theme.font(13.5, weight: .semibold))
                Spacer()
                Text("\(orderedSessions.count) / \(workspace.maxClientSessions)").font(Theme.font(11, weight: .medium).monospacedDigit()).foregroundStyle(Theme.brandInk)
                    .padding(.horizontal, 10).padding(.vertical, 3).background(Theme.brandSoft, in: Capsule())
            }
            if !orderedSessions.isEmpty {
                MBCard(padding: 0) {
                    VStack(spacing: 0) {
                        ForEach(Array(orderedSessions.enumerated()), id: \.element.id) { index, session in
                            let current = session.sessionID == workspace.currentSessionID
                            HStack(spacing: 12) {
                                Image(systemName: sessionDeviceSymbol(session.name))
                                    .font(.system(size: 15, weight: .medium)).foregroundStyle(Theme.brand)
                                    .frame(width: 36, height: 36)
                                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))
                                VStack(alignment: .leading, spacing: 3) {
                                    HStack(spacing: 8) {
                                        Text(session.name.isEmpty ? "未命名设备" : session.name).font(Theme.font(13, weight: .semibold))
                                        if current {
                                            Text("当前设备").font(Theme.font(10.5, weight: .medium)).foregroundStyle(Theme.brandInk)
                                                .padding(.horizontal, 8).padding(.vertical, 2).background(Theme.brandSoft, in: Capsule())
                                        }
                                    }
                                    if let expires = session.expiresAt {
                                        Text("到期时间：\(stamp(expires))").font(Theme.font(11.5)).foregroundStyle(Theme.muted)
                                    }
                                }
                                Spacer()
                                if !current { OutlineButton(title: "撤销登录", danger: true) { revoking = session } }
                            }
                            .padding(.horizontal, 16).padding(.vertical, 13)
                            if index < orderedSessions.count - 1 { Hairline().padding(.leading, 64) }
                        }
                    }
                }
            }
            if loadFailed { Text("登录设备暂时无法加载，请稍后重新打开设置。").font(Theme.font(12)).foregroundStyle(Theme.muted) }
            else if !loaded && orderedSessions.isEmpty { Text("正在加载登录设备…").font(Theme.font(12)).foregroundStyle(Theme.muted) }
            else if orderedSessions.isEmpty { Text("暂无有效登录设备。").font(Theme.font(12)).foregroundStyle(Theme.muted) }
            if let error { Text(error).font(Theme.font(11)).foregroundStyle(Theme.danger) }
        }
        .task { load() }
        .confirmationDialog("撤销该设备的登录？", isPresented: Binding(get: { revoking != nil }, set: { if !$0 { revoking = nil } }), titleVisibility: .visible, presenting: revoking) { session in
            Button("撤销「\(session.name.isEmpty ? "未命名设备" : session.name)」", role: .destructive) { revoke(session.sessionID) }
        }
    }

    private func load() {
        Task {
            do { try await workspace.loadSessions(); error = nil; loadFailed = false }
            catch { loadFailed = true }
            loaded = true
        }
    }

    private func revoke(_ id: String) {
        Task {
            do { try await workspace.revokeSession(id); error = nil }
            catch { self.error = message(of: error) }
        }
    }
}
