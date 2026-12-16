import SwiftUI
import NexClientKit

/// The "我的" root tab screen on iOS: account summary card, Settings entry, theme toggle, and logout.
struct MeView: View {
    let model: AppModel
    let workspace: WorkspaceStore
    @Environment(Navigation.self) private var nav
    @Environment(\.colorScheme) private var colorScheme
    @AppStorage(AppearanceMode.key) private var mode = AppearanceMode.system.rawValue
    @State private var confirmLogout = false

    var body: some View {
        VStack(spacing: 0) {
            header
            ScrollView {
                VStack(spacing: 16) {
                    profileCard
                    actionCard
                }
                .padding(.horizontal, 16)
                .padding(.top, 8)
                .padding(.bottom, 24)
                .frame(maxWidth: 520)
                .frame(maxWidth: .infinity)
            }
        }
        .sheet(isPresented: $confirmLogout) {
            LogoutConfirmationSheet(model: model, isPresented: $confirmLogout)
        }
        .onDebugUI { cmd, _ in
            if cmd == "menulogout" { confirmLogout = true }
        }
    }

    private var header: some View {
        HStack {
            Text("我的")
                .font(.system(size: 20, weight: .bold))
                .foregroundStyle(Theme.foreground)
            Spacer()
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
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
            Divider().overlay(Theme.border).padding(.leading, 58)
            row(
                icon: colorScheme == .dark ? "sun.max" : "moon",
                title: colorScheme == .dark ? "切换浅色模式" : "切换深色模式",
                trailing: .value(colorScheme == .dark ? "深色" : "浅色")
            ) {
                mode = (colorScheme == .dark ? AppearanceMode.light : .dark).rawValue
            }
            Divider().overlay(Theme.border).padding(.horizontal, 12).padding(.vertical, 4)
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

    private func row(
        icon: String,
        title: String,
        danger: Bool = false,
        trailing: Trailing,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: icon)
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(danger ? Theme.danger : Theme.brand)
                    .frame(width: 32, height: 32)
                    .background(
                        danger ? Theme.danger.opacity(0.10) : Theme.wash,
                        in: RoundedRectangle(cornerRadius: 9, style: .continuous)
                    )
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
        .buttonStyle(.plain)
    }
}
