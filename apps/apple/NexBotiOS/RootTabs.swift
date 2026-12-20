import SwiftUI
import NexClientKit

/// The root list owns this inset. A pushed conversation gets the entire bottom
/// safe area for its composer, keyboard and terminal controls.
struct PhoneDirectoryNavigation: ViewModifier {
    let tab: Navigation.RootTab
    let nav: Navigation
    let botSearchOpen: Bool
    // Keep this with the directory. A recreated Agent stack starts with search closed.
    @State private var agentSearchOpen = false

    func body(content: Content) -> some View {
        let searching = tab == .agent ? agentSearchOpen : botSearchOpen
        content
            .onPreferenceChange(AgentDirectorySearchOpen.self) { open in
                if tab == .agent { agentSearchOpen = open }
            }
            .safeAreaInset(edge: .bottom, spacing: 0) {
                if tab != .me && !nav.showMenu && !searching {
                    PhoneWorkspaceDock(active: tab, nav: nav)
                }
            }
    }
}

private struct PhoneWorkspaceDock: View {
    let active: Navigation.RootTab
    let nav: Navigation

    var body: some View {
        PhoneWorkspaceSwitch(active: active, botUnread: nav.botUnreadCount, agentWaiting: nav.agentWaitingCount) { tab in
            nav.openDirectory(tab)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .frame(maxWidth: .infinity)
        .background {
            LinearGradient(colors: [Theme.canvas.opacity(0), Theme.canvas.opacity(0.85), Theme.canvas],
                           startPoint: .top, endPoint: .bottom)
                .ignoresSafeArea(edges: .bottom)
                .allowsHitTesting(false)
        }
    }
}

struct AgentDirectorySearchOpen: PreferenceKey {
    static let defaultValue = false
    static func reduce(value: inout Bool, nextValue: () -> Bool) { value = value || nextValue() }
}

/// Restrict horizontal dragging to the switch so that the screen edge and
/// individual rows retain their own gestures.
struct PhoneWorkspaceSwitch: View {
    let active: Navigation.RootTab
    var botUnread = 0
    var agentWaiting = 0
    let onSelect: (Navigation.RootTab) -> Void
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.colorScheme) private var scheme
    @Environment(\.layoutDirection) private var layoutDirection
    @Namespace private var selection

    static func dragTarget(_ translation: CGSize, layoutDirection: LayoutDirection) -> Navigation.RootTab? {
        let x = translation.width
        guard abs(x) > 30, abs(x) > 2 * abs(translation.height) else { return nil }
        let towardsTrailing = layoutDirection == .leftToRight ? x > 0 : x < 0
        return towardsTrailing ? .agent : .bot
    }

    var body: some View {
        HStack(spacing: 1) {
            segment(.bot, count: botUnread)
            segment(.agent, count: agentWaiting)
        }
        .padding(.horizontal, 4)
        .background {
            Capsule()
                .fill(Theme.secondary)
                .overlay(Capsule().strokeBorder(Theme.border.opacity(0.45)))
        }
        .fixedSize(horizontal: false, vertical: true)
        // A drag across both segments should only activate its destination.
        .highPriorityGesture(DragGesture(minimumDistance: 16).onEnded { drag in
            guard let target = Self.dragTarget(drag.translation, layoutDirection: layoutDirection),
                  target != active else { return }
            onSelect(target)
        })
        .chatFeedback(.selection, trigger: active)
        .animation(reduceMotion ? nil : .snappy(duration: 0.22), value: active)
    }

    private func segment(_ tab: Navigation.RootTab, count: Int) -> some View {
        let selected = tab == active
        return Button { onSelect(tab) } label: {
            HStack(spacing: 5) {
                PlushTabIcon(agent: tab == .agent, size: 26, active: selected)
                    .overlay(alignment: .topTrailing) {
                        if count > 0 && !selected {
                            Circle().fill(Theme.danger).frame(width: 8, height: 8)
                                .overlay(Circle().stroke(Theme.secondary, lineWidth: 1.5))
                                .offset(x: 1)
                        }
                    }
                Text(tab.rawValue)
                    .font(Theme.font(14, weight: .semibold))
                    .lineLimit(1).minimumScaleFactor(0.85)
            }
            .foregroundStyle(selected ? Theme.ink : Theme.muted)
            .padding(.horizontal, 6)
            // Neither a badge nor the selected state changes the width.
            .frame(minWidth: 74, idealWidth: 92, maxWidth: 92, minHeight: 36)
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
        .accessibilityLabel(rootTabAccessibilityLabel(tab, badge: selected ? 0 : count))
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
    return tab == .bot ? "Bot，\(badge) 条未读" : "Agent，\(badge) 个等你处理"
}

struct BotChatToolbar: ToolbarContent {
    let workspace: WorkspaceStore
    let botID: String
    let nav: Navigation
    let isPhone: Bool
    @Binding var switchingAssistant: Bool

    var body: some ToolbarContent {
        ToolbarItem(placement: .principal) {
            AssistantTitleButton(workspace: workspace, botID: botID, nav: nav, isPhone: isPhone, switchingAssistant: $switchingAssistant)
        }
        ToolbarItem(placement: .topBarTrailing) {
            BotDetailButton(workspace: workspace, botID: botID) {
                switchingAssistant = false
                nav.openAgentDetail(botID)
            }
        }
    }
}

/// Shared by ordinary Bot conversations and the standalone topics list.
struct BotDetailButton: View {
    let workspace: WorkspaceStore
    let botID: String
    let action: () -> Void

    var body: some View {
        let hasOpenJobs = !(workspace.state?.badgeOpenJobs(botID: botID).isEmpty ?? true)
        Button(action: action) {
            Image(systemName: "sidebar.right")
                .font(.system(size: 16, weight: .medium))
                .foregroundStyle(Theme.foreground)
                .frame(width: 34, height: 34)
                .overlay(alignment: .topTrailing) {
                    if hasOpenJobs {
                        Circle()
                            .fill(Theme.brand)
                            .frame(width: 7, height: 7)
                            .overlay(Circle().stroke(Theme.canvas, lineWidth: 1.5))
                            .offset(x: -4, y: 5)
                    }
                }
                .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
        }
        .chatPress(.icon)
        .accessibilityLabel("助手详情")
    }
}

struct AssistantTitleButton: View {
    let workspace: WorkspaceStore
    let botID: String
    let nav: Navigation
    let isPhone: Bool
    @Binding var switchingAssistant: Bool
    private var bot: Bot? { workspace.bot(botID) }

    var body: some View {
        let title = Button { switchingAssistant.toggle() } label: {
            HStack(spacing: 6) {
                if let bot { workspace.avatar(of: bot, size: 24, animated: false) }
                nameText
                Image(systemName: "chevron.down")
                    .rotationEffect(.degrees(switchingAssistant ? 180 : 0))
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 8).padding(.vertical, 5)
            .frame(minHeight: isPhone ? 44 : 34)
            .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous))
        }
        .chatPress(.button)
        .accessibilityLabel("\(bot?.name ?? "会话")，切换助手")
        if isPhone {
            title.frame(maxWidth: 220)
                .accessibilityValue(switchingAssistant ? "已展开" : "已收起")
        } else {
            title.popover(isPresented: $switchingAssistant, arrowEdge: .top) {
                AssistantSwitcher(workspace: workspace, selectedID: botID) { id in
                    switchingAssistant = false
                    if id != botID { nav.openChat(id) }
                    else { nav.closeTopic(botID: id) }
                }
                .frame(minWidth: 260, minHeight: 220)
                .presentationCompactAdaptation(.popover)
            }
        }
    }

    private var nameText: some View {
        Text(bot?.name ?? "会话")
            .font(Theme.font(14, weight: .semibold))
            .foregroundStyle(Theme.foreground)
            .lineLimit(1)
    }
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
                        // Six rows, or a search field and five rows. Keep the composer reachable.
                        let rows = count > 6 ? 5 : max(1, count)
                        let height = CGFloat(rows) * 48 + (count > 6 ? 62 : 8)
                        let width: CGFloat = count > 6 ? 248 : 200
                        AssistantSwitcher(workspace: workspace, selectedID: botID, compact: true) { id in
                            isPresented = false
                            if id != botID { nav.openChat(id) }
                            else { nav.closeTopic(botID: id) }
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
