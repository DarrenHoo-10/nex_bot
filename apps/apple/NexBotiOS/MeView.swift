import SwiftUI
import NexClientKit

/// The "我的" root tab screen on iOS: account summary card, Settings entry, appearance selector, and logout.
struct MeView: View {
    let model: AppModel
    let workspace: WorkspaceStore
    let agents: CliAgentsModel
    @Environment(Navigation.self) private var nav
    @AppStorage(AppAppearance.storageKey) private var appearanceRaw = AppAppearance.system.rawValue
    @AppStorage(NexAgentComposerPrefs.companionsKey) private var companionsEnabled = true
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
            VStack(spacing: 16) {
                profileCard
                actionCard
            }
            .padding(.horizontal, 16)
            .padding(.top, 12)
            .padding(.bottom, 24)
            .frame(maxWidth: 520)
            .frame(maxWidth: .infinity)
        }
        .background(Theme.canvas)
        .sheet(isPresented: $confirmLogout) {
            LogoutConfirmationSheet(model: model, isPresented: $confirmLogout)
        }
        .onDebugUI { cmd, _ in
            if cmd == "menulogout" { confirmLogout = true }
        }
    }

    private var profileCard: some View {
        HStack(spacing: 14) {
            AccountAvatar(
                size: 48,
                initial: accountInitial(workspace),
                agentMode: false,
                connected: workspace.connection == .connected
            )
            VStack(alignment: .leading, spacing: 4) {
                Text(accountName(workspace))
                    .font(.headline)
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                Text(workspace.connection == .connected ? "在线" : "正在重新连接…")
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
            }
            Spacer(minLength: 0)
        }
        .padding(16)
        .cardStyle()
    }

    private var actionCard: some View {
        VStack(spacing: 0) {
            row(
                icon: "gearshape",
                title: "设置",
                trailing: .chevron
            ) {
                nav.openSettings()
            }
            Divider().overlay(Theme.hairline).padding(.leading, 58)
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
            Toggle(isOn: Binding(
                get: { agents.notificationsOn },
                set: { next in
                    Task {
                        if !next { agents.setNotifications(false) }
                        else { agents.setNotifications(await AgentNotifier.requestAuthorization()) }
                    }
                }
            )) {
                HStack(spacing: 12) {
                    rowIcon("bell", danger: false)
                    Text("会话通知").font(.body).foregroundStyle(Theme.foreground)
                }
            }
            .tint(Theme.nexAgentAccent)
            .padding(.horizontal, 12).padding(.vertical, 8)
            Divider().overlay(Theme.hairline).padding(.leading, 58)
            Toggle(isOn: $companionsEnabled) {
                HStack(spacing: 12) {
                    rowIcon("sparkles", danger: false)
                    Text("Claude 玩宠").font(.body).foregroundStyle(Theme.foreground)
                }
            }
            .tint(Theme.nexAgentAccent)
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
