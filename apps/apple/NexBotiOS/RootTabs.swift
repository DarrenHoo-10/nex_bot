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
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    private var isAgentSurface: Bool { active == .agent }
    private var barTint: Color { isAgentSurface ? Theme.nexAgentNav : Theme.canvas }

    var body: some View {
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
            Group {
                if reduceTransparency {
                    barTint
                } else {
                    ZStack {
                        Rectangle().fill(.ultraThinMaterial)
                        barTint.opacity(0.78)
                    }
                }
            }
            .ignoresSafeArea(edges: .bottom)
        }
        .overlay(alignment: .top) {
            Rectangle()
                .fill(isAgentSurface ? Theme.nexAgentBorder : Theme.hairline)
                .frame(height: 0.5)
        }
    }

    private func tabButton<Icon: View>(
        _ tab: Navigation.RootTab,
        badge: Int,
        @ViewBuilder icon: () -> Icon
    ) -> some View {
        let selected = active == tab
        let activeForeground = tab == .agent ? Theme.nexAgentInk : Theme.foreground
        let activeFill = tab == .agent ? Theme.nexAgentSurface : Theme.card
        let mutedColor = isAgentSurface ? Theme.nexAgentMuted : Theme.muted
        let shape = RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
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
                    .font(Theme.font(12, weight: selected ? .semibold : .medium))
                    .foregroundStyle(selected ? activeForeground : mutedColor)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, minHeight: 46)
            .padding(.vertical, 3)
            .background {
                if selected {
                    Color.clear.iosToneRaised(shape, fill: activeFill)
                }
            }
            .contentShape(Rectangle())
        }
        .iosTonePress(.row)
        .accessibilityLabel(rootTabAccessibilityLabel(tab, badge: badge))
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func tabBadge(_ count: Int, agent: Bool) -> some View {
        Text(count > 99 ? "99+" : "\(count)")
            .font(Theme.font(10, weight: .semibold).monospacedDigit())
            .foregroundStyle(Theme.onInk)
            .frame(minWidth: 16, minHeight: 16)
            .padding(.horizontal, count > 9 ? 4 : 3)
            .background(agent ? Theme.nexAgentSolid : Theme.brand, in: Capsule())
            .overlay(Capsule().stroke(barTint, lineWidth: 1.5))
    }
}

/// `Bot | Agent` segmented switch for the top of the iPad regular-width sidebar (matches Web `ModeSwitch` and Mac `SidebarModeSwitch`).
struct RootSidebarModeSwitch: View {
    let active: Navigation.RootTab
    let botUnread: Int
    let agentWaiting: Int
    let onSelect: (Navigation.RootTab) -> Void

    private let modes: [Navigation.RootTab] = [.bot, .agent]
    private var selectedMode: Navigation.RootTab { active == .agent ? .agent : .bot }

    private func badgeCount(for mode: Navigation.RootTab) -> Int {
        switch mode {
        case .bot: selectedMode != .bot ? botUnread : 0
        case .agent: selectedMode != .agent ? agentWaiting : 0
        case .me: 0
        }
    }

    private func badgeText(_ count: Int) -> String {
        count > 99 ? "99+" : "\(count)"
    }

    var body: some View {
        ToneSegmentedControl(
            options: modes,
            selection: selectedMode,
            vertical: false,
            expandItems: true,
            onSelect: onSelect
        ) { mode, selected in
            let count = badgeCount(for: mode)
            HStack(spacing: 6) {
                BrandMark(size: 16, agent: mode == .agent)
                Text(mode.rawValue)
                    .font(Theme.font(13, weight: .medium))
                    .foregroundStyle(selected ? Theme.foreground : Theme.muted)
                    .lineLimit(1)
                if count > 0 {
                    Text(badgeText(count))
                        .font(Theme.font(11, weight: .semibold).monospacedDigit())
                        .foregroundStyle(Theme.onInk)
                        .frame(minWidth: 18, minHeight: 18)
                        .padding(.horizontal, count > 9 ? 5 : 0)
                        .background(Theme.brand, in: Capsule())
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 30)
            .accessibilityLabel(count > 0 ? (mode == .agent ? "Agent，\(count) 个等你处理" : "Bot，\(count) 条未读") : mode.rawValue)
        }
        .accessibilityLabel("切换 Bot 或 Agent")
    }
}

private func rootTabAccessibilityLabel(_ tab: Navigation.RootTab, badge: Int) -> String {
    guard badge > 0 else { return tab.rawValue }
    return "\(tab.rawValue)，\(badge) 项待处理"
}

