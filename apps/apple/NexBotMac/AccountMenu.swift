import SwiftUI
import NexClientKit

/// Account popover opened from the bottom of the Mac sidebar (plan §5, `WorkspaceAccount.tsx`).
struct AccountMenu: View {
    let userName: String
    let workspace: WorkspaceStore
    let connected: Bool
    @Binding var appearanceRaw: String
    let agents: CliAgentsModel
    @AppStorage(NexAgentComposerPrefs.companionsKey) private var companionsEnabled = true
    let openSettings: () -> Void
    let editAvatar: () -> Void
    let logout: () -> Void

    private var currentAppearance: AppAppearance {
        AppAppearance(rawValue: appearanceRaw) ?? .system
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 12) {
                if workspace.state?.userAvatar != nil {
                    Button(action: editAvatar) {
                        UserAvatar(workspace: workspace, size: 38)
                    }
                    .buttonStyle(.plain)
                    .help("更换头像")
                    .accessibilityLabel("更换头像")
                } else {
                    UserAvatar(workspace: workspace, size: 38)
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(userName)
                        .font(Theme.font(14, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .lineLimit(1)
                    Text(connected ? "在线" : "正在重新连接…")
                        .font(Theme.font(12.5))
                        .foregroundStyle(Theme.muted)
                        .lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)

            Hairline().padding(.vertical, 4).padding(.horizontal, 6)

            MenuItem(icon: "gearshape", title: "设置", action: openSettings)

            HStack(spacing: 10) {
                Image(systemName: currentAppearance == .light ? "sun.max" : "moon")
                    .font(.system(size: 14))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 18)
                Text("外观")
                    .font(Theme.font(13.5))
                    .foregroundStyle(Theme.foreground)
                Spacer(minLength: 6)
                ToneSegmentedControl(
                    options: AppAppearance.allCases,
                    selection: currentAppearance
                ) { next in
                    appearanceRaw = next.rawValue
                } label: { option, active in
                    Text(option.label)
                        .font(Theme.font(12, weight: active ? .medium : .regular))
                        .foregroundStyle(active ? Theme.foreground : Theme.muted)
                        .padding(.horizontal, 9)
                        .frame(height: 26)
                }
                .accessibilityLabel("外观")
            }
            .padding(.leading, 10)
            .padding(.trailing, 4)
            .frame(minHeight: 42)

            Toggle(isOn: Binding(
                get: { agents.notificationsOn },
                set: { next in
                    Task {
                        if !next { agents.setNotifications(false) }
                        else { agents.setNotifications(await AgentNotifier.requestAuthorization()) }
                    }
                }
            )) {
                HStack(spacing: 10) {
                    Image(systemName: "bell").font(.system(size: 14)).foregroundStyle(Theme.muted).frame(width: 18)
                    Text("会话通知").font(Theme.font(13.5)).foregroundStyle(Theme.foreground)
                }
            }
            .toggleStyle(.switch)
            .controlSize(.small)
            .padding(.horizontal, 10).frame(minHeight: 34)

            Toggle(isOn: $companionsEnabled) {
                HStack(spacing: 10) {
                    Image(systemName: "sparkles").font(.system(size: 14)).foregroundStyle(Theme.muted).frame(width: 18)
                    Text("Claude 玩宠").font(Theme.font(13.5)).foregroundStyle(Theme.foreground)
                }
            }
            .toggleStyle(.switch)
            .controlSize(.small)
            .padding(.horizontal, 10).frame(minHeight: 34)

            Hairline().padding(.vertical, 4).padding(.horizontal, 6)

            MenuItem(icon: "rectangle.portrait.and.arrow.right", title: "退出登录", danger: true, action: logout)
        }
        .padding(6)
        .frame(width: 312)
        .background(Theme.glassStrong)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("账号菜单")
    }
}

private struct MenuItem: View {
    let icon: String
    let title: String
    var danger = false
    let action: () -> Void
    @State private var hover = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: icon)
                    .font(.system(size: 14))
                    .foregroundStyle(danger ? Theme.danger : Theme.muted)
                    .frame(width: 18)
                Text(title)
                    .font(Theme.font(13.5))
                    .foregroundStyle(danger ? Theme.danger : Theme.foreground)
                Spacer()
            }
            .padding(.horizontal, 10)
            .frame(height: 36)
            .background(hover ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
            .contentShape(RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous))
        }
        .buttonStyle(TonePressStyle(.row))
        .onHover { hover = $0 }
    }
}
