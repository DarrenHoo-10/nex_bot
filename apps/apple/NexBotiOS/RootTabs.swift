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
    @Environment(\.colorScheme) private var scheme
    @Namespace private var selection

    // The same control also fits next to the back and inspector buttons inside a chat.
    private var inChat: Bool { selectAssistant != nil }
    private var iconSize: CGFloat { inChat ? 22 : 29 }

    var body: some View {
        HStack(spacing: 1) {
            segment(.bot, count: botUnread)
            segment(.agent, count: agentWaiting)
        }
        .padding(.horizontal, inChat ? 3 : 4)
        .background {
            Capsule()
                .fill(Theme.secondary)
                .overlay(Capsule().strokeBorder(Theme.border.opacity(0.45)))
                .padding(.vertical, inChat ? 2 : 0)
        }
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
            HStack(spacing: inChat ? 5 : 6) {
                Group {
                    if let current {
                        workspace.avatar(of: current, size: iconSize, animated: false)
                    } else {
                        PlushTabIcon(agent: tab == .agent, size: iconSize, active: selected)
                            .scaleEffect(selected || inChat ? 1 : 0.92)
                            .shadow(color: .black.opacity(selected && !inChat ? 0.13 : 0), radius: 1.4, y: 1)
                    }
                }
                .overlay(alignment: .topTrailing) {
                    if count > 0 && !selected {
                        Circle().fill(Theme.danger).frame(width: 8, height: 8)
                            .overlay(Circle().stroke(Theme.secondary, lineWidth: 1.5))
                            .offset(x: 1)
                    }
                }
                Text(current?.name ?? tab.rawValue)
                    .font(Theme.font(inChat ? 14 : 15, weight: selected ? .semibold : .medium))
                    .lineLimit(1).truncationMode(.tail).minimumScaleFactor(0.86)
                if current != nil {
                    Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold))
                }
            }
            .foregroundStyle(selected ? Theme.ink : Theme.muted)
            .padding(.leading, inChat ? 9 : 10)
            .padding(.trailing, inChat ? 9 : 13)
            .frame(minWidth: 64, minHeight: inChat ? 34 : 37)
            .background {
                if selected {
                    Capsule()
                        .fill(scheme == .dark ? Theme.ink.opacity(0.11) : Theme.card)
                        .overlay(Capsule().strokeBorder(Color.white.opacity(scheme == .dark ? 0.09 : 0.85)))
                        .shadow(color: .black.opacity(0.10), radius: 2.5, y: 1)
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
                PlushTabIcon(agent: mode == .agent, size: 26, active: selected)
                Text(mode.rawValue)
                    .font(Theme.font(15, weight: selected ? .semibold : .medium))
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
            .frame(height: 42)
            .accessibilityLabel(count > 0 ? (mode == .agent ? "Agent，\(count) 个等你处理" : "Bot，\(count) 条未读") : mode.rawValue)
        }
        .accessibilityLabel("切换 Bot 或 Agent")
    }
}

private func rootTabAccessibilityLabel(_ tab: Navigation.RootTab, badge: Int) -> String {
    guard badge > 0 else { return tab.rawValue }
    return "\(tab.rawValue)，\(badge) 项待处理"
}

/// The menu is a sibling of the chat's hit targets. No dimming view intercepts
/// the first tap on a message or the composer, and the transcript stays in place.
struct PhoneAssistantMenu: ViewModifier {
    let workspace: WorkspaceStore
    let botID: String
    let nav: Navigation?
    @Binding var isPresented: Bool

    func body(content: Content) -> some View {
        content
            .simultaneousGesture(TapGesture().onEnded { isPresented = false },
                                 including: isPresented ? .all : .subviews)
            .simultaneousGesture(DragGesture(minimumDistance: 12).onChanged { _ in
                if isPresented { isPresented = false }
            }, including: isPresented ? .all : .subviews)
            .overlay(alignment: .top) {
                if let nav, isPresented {
                    GeometryReader { proxy in
                        let count = workspace.bots.count
                        let rows = count > 6 ? 5 : max(1, count)
                        let height = CGFloat(rows) * 48 + (count > 6 ? 62 : 8)
                        let width: CGFloat = count > 6 ? 248 : 200
                        AssistantSwitcher(workspace: workspace, selectedID: botID, compact: true) { id in
                            isPresented = false
                            if id != botID { nav.openChat(id) }
                        }
                        .frame(width: min(width, max(0, proxy.size.width - 24)),
                               height: min(height, max(0, proxy.size.height - 16)))
                        .background(Theme.canvas, in: RoundedRectangle(cornerRadius: 16))
                        .clipShape(RoundedRectangle(cornerRadius: 16))
                        .overlay { RoundedRectangle(cornerRadius: 16).strokeBorder(Theme.border).allowsHitTesting(false) }
                        .shadow(color: .black.opacity(0.18), radius: 12, y: 5)
                        .accessibilityAction(.escape) { isPresented = false }
                        .padding(.top, 5)
                        .frame(maxWidth: .infinity)
                    }
                }
            }
            .onDisappear { isPresented = false }
            .onChange(of: botID) { isPresented = false }
    }
}

/// the first tap on a message or the composer, and the transcript stays in place.
struct PhoneAssistantMenu: ViewModifier {
    let workspace: WorkspaceStore
    let botID: String
    let nav: Navigation?
    @Binding var isPresented: Bool

    func body(content: Content) -> some View {
        content
            .simultaneousGesture(TapGesture().onEnded { isPresented = false },
                                 including: isPresented ? .all : .subviews)
            .simultaneousGesture(DragGesture(minimumDistance: 12).onChanged { _ in
                if isPresented { isPresented = false }
            }, including: isPresented ? .all : .subviews)
            .overlay(alignment: .top) {
                if let nav, isPresented {
                    GeometryReader { proxy in
                        let count = workspace.bots.count
                        // Six rows, or a search field and five rows. Keep the composer reachable.
                        let rows = count > 6 ? 5 : max(1, count)
                        let height = CGFloat(rows) * 48 + (count > 6 ? 62 : 8)
                        let width: CGFloat = count > 6 ? 248 : 200
                        AssistantSwitcher(workspace: workspace, selectedID: botID, compact: true) { id in
                            isPresented = false
                            if id != botID { nav.openChat(id) }
                        }
                        .frame(width: min(width, max(0, proxy.size.width - 24)),
                               height: min(height, max(0, proxy.size.height - 16)))
                        .background(Theme.canvas, in: RoundedRectangle(cornerRadius: 16))
                        .clipShape(RoundedRectangle(cornerRadius: 16))
                        .overlay { RoundedRectangle(cornerRadius: 16).strokeBorder(Theme.border).allowsHitTesting(false) }
                        .shadow(color: .black.opacity(0.18), radius: 12, y: 5)
                        .accessibilityAction(.escape) { isPresented = false }
                        .padding(.top, 5)
                        .frame(maxWidth: .infinity)
                    }
                }
            }
            .onDisappear { isPresented = false }
            .onChange(of: botID) { isPresented = false }
    }
}
