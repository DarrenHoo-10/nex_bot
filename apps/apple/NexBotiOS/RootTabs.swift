import SwiftUI
import NexClientKit

/// The phone's workspace control lives in the header, leaving the keyboard
/// and composer side by side with their content. Swipe only inside the switch:
/// the screen edge, text selection, terminal and row actions own their gestures.
struct PhoneWorkspaceSwitch: View {
    let active: Navigation.RootTab
    var botUnread = 0
    var agentWaiting = 0
    var assistant: Bot?
    var selectAssistant: (() -> Void)?
    let onSelect: (Navigation.RootTab) -> Void
    @Environment(WorkspaceStore.self) private var workspace
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Namespace private var selection

    var body: some View {
        HStack(spacing: 1) {
            segment(.bot, count: botUnread)
            segment(.agent, count: agentWaiting)
        }
        .padding(.horizontal, 3)
        .background { Capsule().fill(Theme.secondary).padding(.vertical, 2) }
        .fixedSize(horizontal: false, vertical: true)
        .simultaneousGesture(DragGesture(minimumDistance: 22).onEnded { drag in
            let x = drag.translation.width
            guard abs(x) > 30, abs(x) > 2 * abs(drag.translation.height) else { return }
            let target: Navigation.RootTab = x < 0 ? .agent : .bot
            if target != active { onSelect(target) }
        })
        .chatFeedback(.selection, trigger: active)
        .animation(reduceMotion ? nil : .snappy(duration: 0.22), value: active)
    }

    private func segment(_ tab: Navigation.RootTab, count: Int) -> some View {
        let selected = tab == active
        let current = tab == .bot ? assistant : nil
        return Button {
            if current != nil, let selectAssistant { selectAssistant() }
            else { onSelect(tab) }
        } label: {
            HStack(spacing: 5) {
                Group {
                    if let current {
                        workspace.avatar(of: current, size: 22, animated: false)
                    } else {
                        PlushTabIcon(agent: tab == .agent, size: 22, active: selected)
                    }
                }
                .overlay(alignment: .topTrailing) {
                    if count > 0 && !selected {
                        Circle().fill(Theme.danger).frame(width: 8, height: 8)
                            .overlay(Circle().stroke(Theme.canvas, lineWidth: 1))
                    }
                }
                Text(current?.name ?? tab.rawValue)
                    .font(Theme.font(14, weight: selected ? .semibold : .medium))
                    .lineLimit(1).truncationMode(.tail).minimumScaleFactor(0.86)
                if current != nil {
                    Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold))
                }
            }
            .foregroundStyle(selected ? Theme.ink : Theme.muted)
            .padding(.horizontal, assistant == nil ? 13 : 9)
            .frame(minWidth: 64, minHeight: 34)
            .background {
                if selected {
                    Capsule().fill(Theme.card)
                        .shadow(color: .black.opacity(0.09), radius: 2, y: 1)
                        .matchedGeometryEffect(id: "tab", in: selection)
                }
            }
            .frame(height: 44).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(current.map { "\($0.name)，切换助手" } ?? rootTabAccessibilityLabel(tab, badge: count))
        .accessibilityAddTraits(selected ? .isSelected : [])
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

    private var isAgentSurface: Bool { active == .agent }
    private var railFill: Color { isAgentSurface ? Theme.nexAgentNav : Theme.canvas }

    var body: some View {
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
            .chatPress(.icon)
            .accessibilityLabel("收起主导航")
            .padding(.bottom, 12)
        }
        .chatFeedback(.selection, trigger: active)
        .padding(.horizontal, 6)
        .frame(width: 68)
        .frame(maxHeight: .infinity)
        .background {
            railFill.ignoresSafeArea()
        }
        .overlay(alignment: .trailing) {
            Rectangle()
                .fill(isAgentSurface ? Theme.nexAgentBorder : Theme.hairline)
                .frame(width: 0.5)
                .ignoresSafeArea()
        }
    }

    private func railButton<Icon: View>(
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
            VStack(spacing: 4) {
                ZStack(alignment: .bottomTrailing) {
                    icon()
                        .frame(width: 28, height: 28)
                    if badge > 0 {
                        Text(badge > 99 ? "99+" : "\(badge)")
                            .font(Theme.font(10, weight: .semibold).monospacedDigit())
                            .foregroundStyle(Theme.onInk)
                            .frame(minWidth: 16, minHeight: 16)
                            .padding(.horizontal, badge > 9 ? 4 : 3)
                            .background(tab == .agent ? Theme.nexAgentSolid : Theme.brand, in: Capsule())
                            .overlay(Capsule().stroke(railFill, lineWidth: 1.5))
                            .offset(x: 8, y: 3)
                    }
                }
                Text(tab.rawValue)
                    .font(Theme.font(12, weight: selected ? .semibold : .medium))
                    .foregroundStyle(selected ? activeForeground : mutedColor)
                    .lineLimit(1)
            }
            .frame(width: 54, height: 54)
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
        let shape = UnevenRoundedRectangle(
            topLeadingRadius: 0,
            bottomLeadingRadius: 0,
            bottomTrailingRadius: IOSToneRadius.md,
            topTrailingRadius: IOSToneRadius.md,
            style: .continuous
        )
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
            .iosToneFloatingSurface(shape)
            .frame(minWidth: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .iosTonePress(.icon)
        .accessibilityLabel(hasAttention ? "展开主导航，有未处理提醒" : "展开主导航")
    }
}
