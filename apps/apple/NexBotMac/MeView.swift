import SwiftUI
import NexClientKit

/// Far-left vertical navigation rail on macOS: Bot, Agent, and 我的.
struct WorkspaceNavRail: View {
    let active: UIState.RootTab
    let botUnread: Int
    let agentWaiting: Int
    let initial: String
    let connected: Bool
    let onCollapse: () -> Void
    let onSelect: (UIState.RootTab) -> Void
    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue
    @State private var collapseHover = false

    private var isAgentSurface: Bool { active == .agent }

    var body: some View {
        let _ = nexAgentSkinRaw
        ZStack(alignment: .bottom) {
            VStack(spacing: 10) {
                Spacer(minLength: 0)
                NavRailButton(
                    title: UIState.RootTab.bot.rawValue,
                    selected: active == .bot,
                    agentAccent: false,
                    agentSurface: isAgentSurface,
                    badge: active != .bot ? botUnread : 0,
                    action: { onSelect(.bot) }
                ) {
                    PlushTabIcon(agent: false, size: 28, active: active == .bot)
                }
                NavRailButton(
                    title: UIState.RootTab.agent.rawValue,
                    selected: active == .agent,
                    agentAccent: true,
                    agentSurface: isAgentSurface,
                    badge: active != .agent ? agentWaiting : 0,
                    action: { onSelect(.agent) }
                ) {
                    PlushTabIcon(agent: true, size: 28, active: active == .agent)
                }
                NavRailButton(
                    title: UIState.RootTab.me.rawValue,
                    selected: active == .me,
                    agentAccent: false,
                    agentSurface: isAgentSurface,
                    badge: 0,
                    action: { onSelect(.me) }
                ) {
                    PersonAvatar(initial: initial, size: 24, online: connected, agentMode: false)
                        .opacity(active == .me ? 1 : 0.85)
                }
                Spacer(minLength: 0)
            }
            .padding(.top, 36)
            .padding(.bottom, 52)

            Button(action: onCollapse) {
                Image(systemName: "sidebar.leading")
                    .font(.system(size: 14))
                    .foregroundStyle(collapseHover ? (isAgentSurface ? Theme.nexAgentInk : Theme.foreground) : (isAgentSurface ? Theme.nexAgentMuted : Theme.muted))
                    .frame(width: 34, height: 34)
                    .background(collapseHover ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .onHover { collapseHover = $0 }
            .help("收起主导航")
            .accessibilityLabel("收起主导航")
            .padding(.bottom, 12)
        }
        .padding(.horizontal, 6)
        .frame(width: 64)
        .frame(maxHeight: .infinity)
        .background {
            if isAgentSurface {
                Theme.nexAgentNav
            } else {
                ZStack {
                    Rectangle().fill(.ultraThinMaterial)
                    Theme.sidebar
                }
            }
        }
        .overlay(alignment: .trailing) {
            Rectangle()
                .fill(isAgentSurface ? Theme.nexAgentBorder : Theme.border)
                .frame(width: 1)
        }
    }
}

/// Centered left-edge handle shown when the macOS 3-tab navigation rail is collapsed.
struct WorkspaceNavRailExpandHandle: View {
    let agentSurface: Bool
    let botUnread: Int
    let agentWaiting: Int
    let onExpand: () -> Void
    @State private var hovering = false

    private var hasAttention: Bool { botUnread > 0 || agentWaiting > 0 }

    var body: some View {
        let shape = UnevenRoundedRectangle(topLeadingRadius: 0, bottomLeadingRadius: 0, bottomTrailingRadius: 11, topTrailingRadius: 11)
        Button(action: onExpand) {
            ZStack {
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(hovering ? (agentSurface ? Theme.nexAgentInk : Theme.foreground) : (agentSurface ? Theme.nexAgentMuted : Theme.muted))
                if hasAttention {
                    Circle()
                        .fill(agentWaiting > 0 ? Theme.nexAgentSolid : Theme.brand)
                        .frame(width: 6, height: 6)
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomTrailing)
                        .padding(.trailing, 4)
                        .padding(.bottom, 7)
                }
            }
            .frame(width: hovering ? 24 : 18, height: 48)
            .background {
                if agentSurface {
                    shape.fill(Theme.nexAgentNav)
                } else {
                    ZStack {
                        shape.fill(.ultraThinMaterial)
                        shape.fill(Theme.sidebar)
                    }
                }
            }
            .overlay {
                shape.strokeBorder(agentSurface ? Theme.nexAgentBorder : Theme.border, lineWidth: 1)
            }
            .shadow(color: Theme.shadowInk.opacity(0.08), radius: 8, x: 2, y: 2)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .animation(.easeOut(duration: 0.14), value: hovering)
        .help("展开主导航")
        .accessibilityLabel(hasAttention ? "展开主导航，有未处理提醒" : "展开主导航")
    }
}

private struct NavRailButton<Icon: View>: View {
    let title: String
    let selected: Bool
    let agentAccent: Bool
    let agentSurface: Bool
    let badge: Int
    let action: () -> Void
    @ViewBuilder let icon: () -> Icon
    @State private var hovering = false

    var body: some View {
        let activeForeground = agentAccent ? Theme.nexAgentAccent : Theme.brandInk
        let activeBackground = agentAccent ? Theme.nexAgentSoft : Theme.brandSoft
        let activeBar = agentAccent ? Theme.nexAgentSolid : Theme.brand
        let mutedColor = agentSurface ? Theme.nexAgentMuted : Theme.muted
        let primaryColor = agentSurface ? Theme.nexAgentInk : Theme.foreground

        Button(action: action) {
            ZStack(alignment: .leading) {
                VStack(spacing: 4) {
                    ZStack(alignment: .bottomTrailing) {
                        icon()
                            .frame(width: 28, height: 28)
                        if badge > 0 {
                            Text(badge > 99 ? "99+" : "\(badge)")
                                .font(.system(size: 9.5, weight: .bold))
                                .foregroundStyle(.white)
                                .frame(minWidth: 16, minHeight: 16)
                                .padding(.horizontal, badge > 9 ? 4 : 3)
                                .background(agentAccent ? Theme.nexAgentSolid : Theme.brand, in: Capsule())
                                .overlay(Capsule().stroke(agentSurface ? Theme.nexAgentNav : Theme.background, lineWidth: 1.5))
                                .offset(x: 8, y: 3)
                        }
                    }
                    Text(title)
                        .font(.system(size: 10.5, weight: selected ? .semibold : .medium))
                        .foregroundStyle(selected ? activeForeground : (hovering ? primaryColor : mutedColor))
                        .lineLimit(1)
                }
                .frame(width: 52, height: 52)
                .background(
                    selected ? activeBackground : (hovering ? Theme.wash : .clear),
                    in: RoundedRectangle(cornerRadius: 13, style: .continuous)
                )
                if selected {
                    Capsule()
                        .fill(activeBar)
                        .frame(width: 3, height: 22)
                        .offset(x: -6)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .help(title)
        .accessibilityLabel(badge > 0 ? "\(title)，\(badge) 项待处理" : title)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// The "我的" root tab screen on macOS: account card, Settings entry, theme toggle, and logout.
struct MacMeView: View {
    let workspace: WorkspaceStore
    @Environment(UIState.self) private var ui
    @Environment(\.colorScheme) private var scheme
    @AppStorage(AppearanceOverride.key) private var appearance = "system"

    private var accountName: String { workspace.account?.displayName ?? "NexorAI 账号" }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                Text("我的")
                    .font(.system(size: 26, weight: .bold))
                    .foregroundStyle(Theme.foreground)

                MBCard(padding: 18) {
                    HStack(spacing: 14) {
                        PersonAvatar(
                            initial: workspace.account?.initial ?? "N",
                            size: 48,
                            online: workspace.connection == .connected,
                            agentMode: false
                        )
                        VStack(alignment: .leading, spacing: 4) {
                            Text(accountName)
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundStyle(Theme.foreground)
                                .lineLimit(1)
                            Text(workspace.connection == .connected ? "在线" : "正在重新连接…")
                                .font(.system(size: 12))
                                .foregroundStyle(Theme.muted)
                        }
                        Spacer(minLength: 0)
                    }
                }

                MBCard(padding: 6) {
                    VStack(spacing: 2) {
                        MeActionRow(
                            icon: "gearshape",
                            title: "设置",
                            chevron: true
                        ) {
                            ui.openSettings()
                        }
                        MeActionRow(
                            icon: scheme == .dark ? "sun.max" : "moon",
                            title: scheme == .dark ? "切换浅色模式" : "切换深色模式",
                            value: scheme == .dark ? "深色" : "浅色"
                        ) {
                            appearance = scheme == .dark ? "light" : "dark"
                        }
                        Hairline().padding(.horizontal, 10).padding(.vertical, 6)
                        MeActionRow(
                            icon: "rectangle.portrait.and.arrow.right",
                            title: "退出当前账号",
                            danger: true
                        ) {
                            ui.logoutConfirmOpen = true
                        }
                    }
                }
            }
            .frame(maxWidth: 480, alignment: .leading)
            .padding(.horizontal, 32)
            .padding(.top, 52)
            .padding(.bottom, 36)
            .frame(maxWidth: .infinity)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

private struct MeActionRow: View {
    let icon: String
    let title: String
    var chevron = false
    var value: String? = nil
    var danger = false
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: icon)
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(danger ? Theme.danger : Theme.brand)
                    .frame(width: 32, height: 32)
                    .background(
                        danger ? Theme.danger.opacity(0.10) : Theme.wash,
                        in: RoundedRectangle(cornerRadius: 9, style: .continuous)
                    )
                Text(title)
                    .font(.system(size: 13.5, weight: .medium))
                    .foregroundStyle(danger ? Theme.danger : Theme.foreground)
                Spacer(minLength: 0)
                if let value {
                    Text(value)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.muted)
                }
                if chevron {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.muted)
                }
            }
            .padding(.horizontal, 10)
            .frame(height: 48)
            .background(hovering ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
    }
}
