import CryptoKit
import NexClientKit
import SwiftUI

@MainActor @Observable
final class FloatingPreferences {
    static let shared = FloatingPreferences()

    private static let prefix = "nexbot.macFloat."
    private let defaults: UserDefaults
    private var accounts: [String: String]
    var enabled: Bool { didSet { save(enabled, "enabled") } }
    var snap: Bool { didSet { save(snap, "snap") } }
    var usage: Bool { didSet { save(usage, "usage") } }
    var local: Bool { didSet { save(local, "local") } }
    var weekly: Bool { didSet { save(weekly, "weekly") } }

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        func read(_ suffix: String, fallback: Bool = true) -> Bool {
            defaults.object(forKey: Self.prefix + suffix) as? Bool ?? fallback
        }
        accounts = defaults.dictionary(forKey: Self.prefix + "accounts") as? [String: String] ?? [:]
        enabled = read("enabled", fallback: false)
        snap = read("snap")
        usage = read("usage")
        local = read("local")
        weekly = read("weekly")
    }

    private func save(_ value: Bool, _ suffix: String) {
        defaults.set(value, forKey: Self.prefix + suffix)
    }

    private func key(_ scope: String) -> String {
        Data(SHA256.hash(data: Data(scope.utf8))).base64EncodedString()
    }

    func account(for scope: String?) -> String {
        guard let scope else { return "" }
        return accounts[key(scope)] ?? ""
    }

    func select(_ account: String, for scope: String?) {
        guard let scope else { return }
        accounts[key(scope)] = account.isEmpty ? nil : account
        defaults.set(accounts, forKey: Self.prefix + "accounts")
    }

    func selected(in accounts: [AgentQuotaAccountInfo], scope: String?) -> AgentQuotaAccountInfo? {
        guard scope != nil else { return nil }
        let account = account(for: scope)
        if !account.isEmpty { return accounts.first { $0.id == account } }
        let candidates = accounts.filter { weekly ? $0.weekly != nil : $0.fiveHour != nil }
        let here = candidates.filter(\.onDevice)
        if here.count == 1 { return here.first }
        return candidates.count == 1 ? candidates.first : nil
    }
}

@MainActor @Observable
final class FloatingUsage {
    struct Source: Equatable {
        let workspace: String?
        let device: String
        let local: Bool
        let visible: Bool
    }

    private(set) var accounts: [AgentQuotaAccountInfo] = []
    private(set) var tokens = "—"

    func clear() {
        accounts = []
        tokens = "—"
    }

    static func tokenText(_ data: CliStatsOverviewResponse?, device: String?) -> String {
        guard let data, data.configured, data.error == nil, let n = data.summary?.totalTokens, n >= 0 else { return "—" }
        // Missing collector mappings can yield an unfiltered total even with a matching device ID.
        if let device {
            guard !device.isEmpty, data.deviceId == device, let installation = data.installationId,
                  !installation.isEmpty, installation != "all" else { return "—" }
        }
        if n < 1_000 { return String(n) }
        let (factor, unit) = n >= 1_000_000_000 ? (1e9, "B") : n >= 1_000_000 ? (1e6, "M") : (1e3, "K")
        let value = Double(n) / factor
        let rounded = value >= 100 ? value.rounded() : (value * 10).rounded() / 10
        // Do not round to 1000K or 1000M before the next unit is reached.
        if rounded == 1_000 && unit != "B" {
            return String(Double(n / Int(factor / 10)) / 10) + unit
        }
        return (rounded == rounded.rounded() ? String(Int(rounded)) : String(rounded)) + unit
    }

    static func percent(_ value: Double?) -> String {
        guard let value else { return "—" }
        return value > 0 && value < 1 ? "<1%" : "\(Int(value.rounded()))%"
    }

    /// Both windows use the workspace cache. The settings pane never requests the token overview.
    func observe(_ source: Source, workspace: WorkspaceStore?, settingsOnly: Bool = false) async {
        clear()
        guard source.visible, let workspace, let scope = source.workspace else { return }
        let device = source.local ? source.device : nil
        var lastDay: String?
        while !Task.isCancelled && scope == workspace.agentWorkspaceScope {
            let day = CliStatsQuery.today()
            if lastDay != day { tokens = "—" }
            lastDay = day
            let quotas = try? await workspace.client.cachedStatsQuotas()
            guard !Task.isCancelled, scope == workspace.agentWorkspaceScope else { return }
            accounts = AgentComposerTelemetrySnapshot.buildAccounts(
                quotas: quotas, deviceId: source.device, failed: quotas?.error != nil
            )
            if !settingsOnly && device != "" {
                let page = try? await workspace.client.readStats(CliStatsQuery(deviceID: device))
                guard !Task.isCancelled, scope == workspace.agentWorkspaceScope else { return }
                if case .overview(let data) = page { tokens = Self.tokenText(data, device: device) }
                else { tokens = "—" }
            }
            try? await Task.sleep(for: .seconds(30))
        }
    }
}

struct FloatingSettingsSection: View {
    let workspace: WorkspaceStore
    @Bindable private var preferences = FloatingPreferences.shared
    @State private var usage = FloatingUsage()
    private let controller = FloatingPanelController.shared

    var body: some View {
        let source = FloatingUsage.Source(
            workspace: workspace.agentWorkspaceScope, device: LocalDeviceController.shared.state.deviceID,
            local: false, visible: preferences.enabled && preferences.usage
        )
        VStack(alignment: .leading, spacing: 10) {
            Text("悬浮窗").font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.muted)
            MBCard(padding: 0) {
                VStack(spacing: 0) {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("启用悬浮窗")
                            Text("主窗口收起时显示").font(Theme.font(11.5)).foregroundStyle(Theme.muted)
                        }
                        Spacer()
                        Toggle("启用悬浮窗", isOn: Binding(get: { preferences.enabled }, set: { controller.setEnabled($0) }))
                            .labelsHidden()
                    }
                    .padding(.horizontal, 16).padding(.vertical, 13)
                    Group {
                        row("贴边吸附") { Toggle("贴边吸附", isOn: $preferences.snap).labelsHidden() }
                        row("显示用量环") { Toggle("显示用量环", isOn: $preferences.usage).labelsHidden() }
                        if preferences.usage {
                            row("Token 统计范围") {
                                Picker("Token 统计范围", selection: $preferences.local) {
                                    Text("本机").tag(true)
                                    Text("全部设备").tag(false)
                                }.pickerStyle(.segmented).labelsHidden().frame(width: 168)
                            }
                            row("额度账号") {
                                let selected = preferences.selected(in: usage.accounts, scope: source.workspace)
                                let account = preferences.account(for: source.workspace)
                                let auto = account.isEmpty ? selected.map { "自动 · \($0.title)" } : nil
                                Picker("额度账号", selection: Binding(
                                    get: { preferences.account(for: source.workspace) },
                                    set: { preferences.select($0, for: source.workspace) }
                                )) {
                                    Text(auto ?? "自动选择").tag("")
                                    if !account.isEmpty && selected == nil {
                                        Text("账号不可用").tag(account)
                                    }
                                    ForEach(usage.accounts) { item in Text(item.title).tag(item.id) }
                                }.labelsHidden().frame(maxWidth: 230).disabled(source.workspace == nil)
                            }
                            row("外圈显示") {
                                Picker("外圈显示", selection: $preferences.weekly) {
                                    Text("每周").tag(true)
                                    Text("5 小时").tag(false)
                                }.pickerStyle(.segmented).labelsHidden().frame(width: 168)
                            }
                        }
                    }.disabled(!preferences.enabled)
                    row("恢复悬浮窗位置") {
                        Button("恢复", action: controller.resetPosition)
                    }
                }
                .font(Theme.font(13.5, weight: .medium))
                .foregroundStyle(Theme.foreground)
                .toggleStyle(.switch)
                .controlSize(.small)
            }
        }
        .task(id: source) { await usage.observe(source, workspace: workspace, settingsOnly: true) }
    }

    @ViewBuilder private func row<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        Hairline().padding(.leading, 16)
        HStack {
            Text(title)
            Spacer(minLength: 12)
            content()
        }
        .padding(.horizontal, 16).padding(.vertical, 13)
    }
}
