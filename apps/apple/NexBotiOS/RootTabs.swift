import SwiftUI
import NexClientKit

/// Bottom tab bar for iPhone / compact width: Bot, Agent, and 我的.
struct RootBottomTabBar: View {
    let active: Navigation.RootTab
    let botUnread: Int
    let agentWaiting: Int
    let initial: String
    let connected: Bool
    let onSelect: (Navigation.RootTab) -> Void
    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue

    private var isAgentSurface: Bool { active == .agent }

    var body: some View {
        let _ = nexAgentSkinRaw
        HStack(spacing: 4) {
            tabButton(.bot, badge: active != .bot ? botUnread : 0) {
                PlushTabIcon(agent: false, size: 26, active: active == .bot)
            }
            tabButton(.agent, badge: active != .agent ? agentWaiting : 0) {
                PlushTabIcon(agent: true, size: 26, active: active == .agent)
            }
            tabButton(.me, badge: 0) {
                AccountAvatar(size: 22, initial: initial, agentMode: false, connected: connected)
                    .opacity(active == .me ? 1 : 0.85)
            }
        }
        .padding(.horizontal, 10)
        .padding(.top, 6)
        .padding(.bottom, 6)
        .background {
            if isAgentSurface {
                Theme.nexAgentNav.ignoresSafeArea(edges: .bottom)
            } else {
                ZStack {
                    Rectangle().fill(.ultraThinMaterial)
                    Theme.glassStrong.opacity(0.65)
                }
                .ignoresSafeArea(edges: .bottom)
            }
        }
        .overlay(alignment: .top) {
            Rectangle()
                .fill(isAgentSurface ? Theme.nexAgentBorder : Theme.border)
                .frame(height: 1)
        }
    }

    private func tabButton<Icon: View>(
        _ tab: Navigation.RootTab,
        badge: Int,
        @ViewBuilder icon: () -> Icon
    ) -> some View {
        let selected = active == tab
        let activeForeground = tab == .agent ? Theme.nexAgentAccent : Theme.brandInk
        let activeBackground = tab == .agent ? Theme.nexAgentSoft : Theme.brandSoft
        let mutedColor = isAgentSurface ? Theme.nexAgentMuted : Theme.muted
        return Button {
            onSelect(tab)
        } label: {
            VStack(spacing: 3) {
                ZStack(alignment: .bottomTrailing) {
                    icon()
                        .frame(width: 28, height: 26)
                    if badge > 0 {
                        tabBadge(badge, agent: tab == .agent)
                            .offset(x: 8, y: 3)
                    }
                }
                Text(tab.rawValue)
                    .font(.system(size: 10.5, weight: selected ? .semibold : .medium))
                    .foregroundStyle(selected ? activeForeground : mutedColor)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, minHeight: 46)
            .padding(.vertical, 3)
            .background(
                selected ? activeBackground : Color.clear,
                in: RoundedRectangle(cornerRadius: 12, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(rootTabAccessibilityLabel(tab, badge: badge))
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func tabBadge(_ count: Int, agent: Bool) -> some View {
        Text(count > 99 ? "99+" : "\(count)")
            .font(.system(size: 10, weight: .bold))
            .foregroundStyle(.white)
            .frame(minWidth: 16, minHeight: 16)
            .padding(.horizontal, count > 9 ? 4 : 3)
            .background(agent ? Theme.nexAgentSolid : Theme.brand, in: Capsule())
            .overlay(Capsule().stroke(isAgentSurface ? Theme.nexAgentNav : Theme.background, lineWidth: 1.5))
    }
}

/// Left vertical navigation rail for iPad / regular width: Bot, Agent, and 我的.
struct RootSideRail: View {
    let active: Navigation.RootTab
    let botUnread: Int
    let agentWaiting: Int
    let initial: String
    let connected: Bool
    let onCollapse: () -> Void
    let onSelect: (Navigation.RootTab) -> Void
    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue

    private var isAgentSurface: Bool { active == .agent }

    var body: some View {
        let _ = nexAgentSkinRaw
        ZStack(alignment: .bottom) {
            VStack(spacing: 10) {
                Spacer(minLength: 0)
                railButton(.bot, badge: active != .bot ? botUnread : 0) {
                    PlushTabIcon(agent: false, size: 28, active: active == .bot)
                }
                railButton(.agent, badge: active != .agent ? agentWaiting : 0) {
                    PlushTabIcon(agent: true, size: 28, active: active == .agent)
                }
                railButton(.me, badge: 0) {
                    AccountAvatar(size: 24, initial: initial, agentMode: false, connected: connected)
                        .opacity(active == .me ? 1 : 0.85)
                }
                Spacer(minLength: 0)
            }
            .padding(.top, 16)
            .padding(.bottom, 54)

            Button(action: onCollapse) {
                Image(systemName: "sidebar.leading")
                    .font(.system(size: 15))
                    .foregroundStyle(isAgentSurface ? Theme.nexAgentMuted : Theme.muted)
                    .frame(width: 36, height: 36)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("收起主导航")
            .padding(.bottom, 12)
        }
        .padding(.horizontal, 6)
        .frame(width: 68)
        .frame(maxHeight: .infinity)
        .background {
            if isAgentSurface {
                Theme.nexAgentNav.ignoresSafeArea()
            } else {
                ZStack {
                    Rectangle().fill(.ultraThinMaterial)
                    Theme.sidebar
                }
                .ignoresSafeArea()
            }
        }
        .overlay(alignment: .trailing) {
            Rectangle()
                .fill(isAgentSurface ? Theme.nexAgentBorder : Theme.border)
                .frame(width: 1)
                .ignoresSafeArea()
        }
    }

    private func railButton<Icon: View>(
        _ tab: Navigation.RootTab,
        badge: Int,
        @ViewBuilder icon: () -> Icon
    ) -> some View {
        let selected = active == tab
        let activeForeground = tab == .agent ? Theme.nexAgentAccent : Theme.brandInk
        let activeBackground = tab == .agent ? Theme.nexAgentSoft : Theme.brandSoft
        let mutedColor = isAgentSurface ? Theme.nexAgentMuted : Theme.muted
        return Button {
            onSelect(tab)
        } label: {
            VStack(spacing: 4) {
                ZStack(alignment: .bottomTrailing) {
                    icon()
                        .frame(width: 28, height: 28)
                    if badge > 0 {
                        Text(badge > 99 ? "99+" : "\(badge)")
                            .font(.system(size: 10, weight: .bold))
                            .foregroundStyle(.white)
                            .frame(minWidth: 16, minHeight: 16)
                            .padding(.horizontal, badge > 9 ? 4 : 3)
                            .background(tab == .agent ? Theme.nexAgentSolid : Theme.brand, in: Capsule())
                            .overlay(Capsule().stroke(isAgentSurface ? Theme.nexAgentNav : Theme.background, lineWidth: 1.5))
                            .offset(x: 8, y: 3)
                    }
                }
                Text(tab.rawValue)
                    .font(.system(size: 10.5, weight: selected ? .semibold : .medium))
                    .foregroundStyle(selected ? activeForeground : mutedColor)
                    .lineLimit(1)
            }
            .frame(width: 54, height: 54)
            .background(
                selected ? activeBackground : Color.clear,
                in: RoundedRectangle(cornerRadius: 13, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(rootTabAccessibilityLabel(tab, badge: badge))
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

private func rootTabAccessibilityLabel(_ tab: Navigation.RootTab, badge: Int) -> String {
    guard badge > 0 else { return tab.rawValue }
    if tab == .agent { return "Agent，\(badge) 个需要你处理" }
    return "\(tab.rawValue)，\(badge) 项待处理"
}

/// Centered left-edge handle shown when the iPad 3-tab side rail is collapsed.
struct RootSideRailExpandHandle: View {
    let agentSurface: Bool
    let botUnread: Int
    let agentWaiting: Int
    let onExpand: () -> Void

    private var hasAttention: Bool { botUnread > 0 || agentWaiting > 0 }

    var body: some View {
        let shape = UnevenRoundedRectangle(topLeadingRadius: 0, bottomLeadingRadius: 0, bottomTrailingRadius: 11, topTrailingRadius: 11)
        Button(action: onExpand) {
            ZStack {
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(agentSurface ? Theme.nexAgentMuted : Theme.muted)
                if hasAttention {
                    Circle()
                        .fill(agentWaiting > 0 ? Theme.nexAgentSolid : Theme.brand)
                        .frame(width: 6, height: 6)
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomTrailing)
                        .padding(.trailing, 4)
                        .padding(.bottom, 7)
                }
            }
            .frame(width: 20, height: 50)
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
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(hasAttention ? "展开主导航，有未处理提醒" : "展开主导航")
    }
}
