import SwiftUI
import UIKit
import NexClientKit

/// The "我的" root tab screen on iOS: account summary card, Settings entry, appearance selector, and logout.
struct MeView: View {
    let model: AppModel
    let workspace: WorkspaceStore
    let agents: CliAgentsModel
    var asSheet: Bool = false
    @Environment(Navigation.self) private var nav
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @AppStorage(AppAppearance.storageKey) private var appearanceRaw = AppAppearance.system.rawValue
    @AppStorage("nexbot.liveActivity") private var liveActivity = true
    @State private var confirmLogout = false

    private var appearance: AppAppearance { AppAppearance(rawValue: appearanceRaw) ?? .system }

    private var appearanceBinding: Binding<AppAppearance> {
        Binding(
            get: { appearance },
            set: { appearanceRaw = $0.rawValue }
        )
    }

    private var appearanceIcon: String {
        switch appearance {
        case .system: "circle.lefthalf.filled"
        case .light: "sun.max"
        case .dark: "moon"
        }
    }

    var body: some View {
        ScrollView {
            VStack(spacing: asSheet ? 10 : 14) {
                profileCard
                shortcutsCard
                actionCard
            }
            .padding(.horizontal, 16)
            .padding(.top, asSheet ? 18 : 12)
            .padding(.bottom, asSheet ? 16 : 24)
            .frame(maxWidth: 520)
            .frame(maxWidth: .infinity)
        }
        .scrollBounceBehavior(.basedOnSize)
        .background(asSheet ? Color.clear : Theme.canvas)
        .presentationDetents(asSheet ? [.height(460), .large] : [.large])
        .presentationDragIndicator(asSheet ? .visible : .hidden)
        .presentationCornerRadius(IOSToneRadius.xl)
        .presentationBackground {
            if !asSheet || reduceTransparency {
                Theme.canvas
            } else {
                ZStack {
                    Rectangle().fill(.ultraThinMaterial)
                    Theme.canvas.opacity(0.84)
                }
            }
        }
        .sheet(isPresented: $confirmLogout) {
            LogoutConfirmationSheet(model: model, isPresented: $confirmLogout)
        }
        .onDebugUI { cmd, _ in
            if cmd == "menulogout" { confirmLogout = true }
        }
    }

    private var profileCard: some View {
        HStack(spacing: 14) {
            EditUserAvatarButton(workspace: workspace, size: 48, connected: workspace.connection == .connected)
            Button {
                nav.openSettings(.account, direct: true)
            } label: {
                HStack(spacing: 14) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(accountName(workspace))
                            .font(.headline)
                            .foregroundStyle(Theme.foreground)
                            .lineLimit(1)
                        Text(workspace.connection == .connected ? "在线 · 账号与登录设备" : "正在重新连接…")
                            .font(.caption)
                            .foregroundStyle(Theme.muted)
                    }
                    Spacer(minLength: 0)
                    Image(systemName: "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Theme.muted)
                }
                .contentShape(Rectangle())
            }
            .iosTonePress(.row)
        }
        .padding(16)
        .cardStyle()
    }

    private var shortcutsCard: some View {
        VStack(spacing: 0) {
            row(
                icon: SettingsCategory.stats.icon,
                title: SettingsCategory.stats.rawValue,
                trailing: .chevron
            ) {
                nav.openSettings(.stats, direct: true)
            }
            Divider().overlay(Theme.hairline).padding(.leading, 58)
            row(
                icon: "gearshape",
                title: "设置",
                trailing: .chevron
            ) {
                nav.openSettings()
            }
        }
        .padding(6)
        .cardStyle()
    }

    private var actionCard: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 12) {
                    rowIcon(appearanceIcon, danger: false)
                    Text("外观")
                        .font(.body)
                        .foregroundStyle(Theme.foreground)
                    Spacer(minLength: 0)
                }
                IOSToneSegmentedControl(
                    items: AppAppearance.allCases,
                    selection: appearanceBinding,
                    label: \.label
                )
                .accessibilityLabel("外观")
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 12)
            Divider().overlay(Theme.hairline).padding(.leading, 58)
            MessageNotificationsControl(showIcon: true)
                .padding(.horizontal, 12).padding(.vertical, 8)
            Divider().overlay(Theme.hairline).padding(.leading, 58)
            Toggle(isOn: $liveActivity) {
                HStack(spacing: 12) {
                    rowIcon("waveform", danger: false)
                    Text("实时活动").font(.body).foregroundStyle(Theme.foreground)
                }
            }
            .tint(Theme.brand)
            .padding(.horizontal, 12).padding(.vertical, 8)
            Divider().overlay(Theme.hairline).padding(.horizontal, 12).padding(.vertical, 4)
            row(
                icon: "rectangle.portrait.and.arrow.right",
                title: "退出当前账号",
                danger: true,
                trailing: .none
            ) {
                confirmLogout = true
            }
        }
        .padding(6)
        .cardStyle()
    }

    private enum Trailing { case none, chevron, value(String) }

    private func rowIcon(_ icon: String, danger: Bool) -> some View {
        Image(systemName: icon)
            .font(.system(size: 15, weight: .medium))
            .foregroundStyle(danger ? Theme.danger : Theme.foreground)
            .frame(width: 32, height: 32)
            .background(
                danger ? Theme.danger.opacity(0.10) : Theme.inset,
                in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
            )
    }

    private func row(
        icon: String,
        title: String,
        danger: Bool = false,
        trailing: Trailing,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 12) {
                rowIcon(icon, danger: danger)
                Text(title)
                    .font(.body)
                    .foregroundStyle(danger ? Theme.danger : Theme.foreground)
                Spacer(minLength: 0)
                switch trailing {
                case .none:
                    EmptyView()
                case .chevron:
                    Image(systemName: "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Theme.muted)
                case .value(let text):
                    Text(text)
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 12)
            .contentShape(Rectangle())
        }
        .iosTonePress(.row)
    }
}

/// Unified message-notification switch shared by「我的」and「设置 → 通用」so both entries never conflict.
struct MessageNotificationsControl: View {
    var showIcon: Bool = true
    @Environment(\.openURL) private var openURL
    private var push: RemoteNotifications { RemoteNotifications.shared }

    private var readiness: MobilePushReadiness { push.readiness }

    private var subtitle: String {
        if let status = readiness.statusText {
            return status
        }
        if push.isLegacyCustomScope {
            return push.customScopeSummary
        }
        if push.masterEnabled && push.mutedBotCount > 0 {
            return "Bot 与 Agent 主会话，结束后通知 · 已静音 \(push.mutedBotCount) 个 Bot"
        }
        return "Bot 与 Agent 主会话，结束后通知"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Toggle(isOn: Binding(
                get: { push.isEffectivelyEnabled },
                set: { next in
                    Task { await push.setMasterEnabled(next) }
                }
            )) {
                HStack(spacing: 12) {
                    if showIcon {
                        Image(systemName: "bell")
                            .font(.system(size: 15, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .frame(width: 32, height: 32)
                            .background(
                                Theme.inset,
                                in: RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
                            )
                    }
                    VStack(alignment: .leading, spacing: 2) {
                        Text("消息通知")
                            .font(.body)
                            .foregroundStyle(Theme.foreground)
                        Text(subtitle)
                            .font(.caption)
                            .foregroundStyle(readiness.isWarning ? Theme.danger : Theme.muted)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            .tint(Theme.brand)

            if readiness.action != .none || push.isLegacyCustomScope {
                HStack(spacing: 14) {
                    if showIcon { Spacer().frame(width: 44) }
                    switch readiness.action {
                    case .openSettings:
                        Button("前往系统设置") {
                            if let url = URL(string: UIApplication.openSettingsURLString) {
                                openURL(url)
                            }
                        }
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Theme.brand)
                    case .requestPermission:
                        Button("开启权限") {
                            Task { await push.setMasterEnabled(true) }
                        }
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Theme.brand)
                    case .retry:
                        Button("重试") {
                            push.retryRegistration()
                        }
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Theme.brand)
                    case .none:
                        EmptyView()
                    }
                    if push.isLegacyCustomScope && !push.showsPermissionDenied {
                        Button("切换到全部通知") {
                            Task { await push.switchToAllNotifications() }
                        }
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Theme.brand)
                    }
                    Spacer(minLength: 0)
                }
            }
        }
    }
}
