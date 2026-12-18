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
