import SwiftUI
import NexClientKit

/// The sidebar of the web UI: brand, search, contacts and the account card. It collapses to an avatar-only dock
/// (`UIState.railOpen`, persisted under `nexbot.rail`).
struct ContactsList: View {
    let workspace: WorkspaceStore
    let agents: CliAgentsModel
    @Environment(UIState.self) private var ui
    @Environment(AppModel.self) private var model
    @Environment(ContactPreferences.self) private var preferences
    @FocusState private var searchFocused: Bool
    @State private var focusSearchOnOpen = false
    @State private var groupTarget: NativeGroupTarget?
    @State private var showCreateHub = false
    @State private var pendingCreatedGroupID: String?
    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue

    private var collapsed: Bool { !ui.railOpen }
    private var query: String { ui.contactSearch }
    private var groups: (pinned: [Bot], rest: [Bot]) { preferences.groups(of: workspace.bots) }
    private var trimmedQuery: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var searching: Bool { !collapsed && !trimmedQuery.isEmpty }

    var body: some View {
        VStack(spacing: 0) {
            topBar
            if collapsed {
                modeToggleCollapsed
            }
            if ui.agentsVisible && !collapsed {
                let _ = nexAgentSkinRaw
                let canViewTimeline = workspace.state?.workspaceAdmin == true
                AgentSessionList(
                    model: agents,
                    selected: ui.agentComposing == nil && !(canViewTimeline && ui.agentTimeline) ? agents.selectedKey : nil,
                    onSelect: { key in ui.agentTimeline = false; ui.agentComposing = nil; agents.select(key) },
                    onCreate: { ui.agentTimeline = false; ui.agentComposing = AgentNewTarget(session: agents.selected) },
                    onNew: { ui.agentTimeline = false; ui.agentComposing = AgentNewTarget(deviceId: $0, cwd: $1) },
                    onTimeline: canViewTimeline ? { ui.agentComposing = nil; ui.agentTimeline = true } : nil,
                    timelineSelected: canViewTimeline && ui.agentTimeline && ui.agentComposing == nil
                )
            } else {
                searchField
                let navigation = collapsed ? AnyLayout(VStackLayout(spacing: 0)) : AnyLayout(HStackLayout(spacing: 2))
                navigation {
                    WorkspaceRailButton(title: "待办", symbol: "checklist", active: ui.page == .todos, collapsed: collapsed,
                                        summary: workspace.state?.todoSummary) { ui.page = .todos }
                    if !ui.agentsVisible {
                        WorkspaceRailButton(title: "知识库", symbol: "books.vertical", active: ui.page == .library, collapsed: collapsed) {
                            ui.page = .library
                        }
                    }
                }
                .disabled(workspace.state == nil)
                if !collapsed {
                    HStack {
                        Text("对话")
                        Spacer()
                        Text("\(workspace.bots.count)")
                    }
                    .font(.system(size: 11)).foregroundStyle(Theme.muted)
                    .padding(.horizontal, WorkspaceDirectory.labelInset)
                    .frame(minHeight: WorkspaceDirectory.labelHeight)
                    .padding(.top, WorkspaceDirectory.gap)
                }

                if workspace.state == nil {
                    VStack(spacing: 10) {
                        ProgressView()
                        if !collapsed { Text(workspace.notice ?? "正在连接…").font(.system(size: 12)).foregroundStyle(Theme.muted) }
                    }.frame(maxWidth: .infinity, maxHeight: .infinity)
                } else if searching {
                    NativeGroupRows(workspace: workspace, query: trimmedQuery, scrollSearch: true) { groupTarget = $0 }
                    ConversationSearchResults(workspace: workspace, query: trimmedQuery)
                        .id(SearchIdentity(query: trimmedQuery, sync: workspace.sync))
                } else {
                    let g = groups
                    ScrollView {
                        LazyVStack(spacing: 0) {
                            NativeGroupRows(workspace: workspace, collapsed: collapsed) { groupTarget = $0 }
                            section("置顶", g.pinned, showHeader: true)
                            section("我的 Agent", g.rest, showHeader: false)
                            if g.pinned.isEmpty && g.rest.isEmpty && !collapsed {
                                VStack(spacing: 8) {
                                    Text("你的 Agent 会出现在这里").font(.system(size: 12)).foregroundStyle(Theme.muted)
                                    Button { AgentUI.shared.createAgent() } label: {
                                        Text("创建第一个 Agent").font(.system(size: 12)).foregroundStyle(Theme.brand).contentShape(Rectangle())
                                    }
                                    .buttonStyle(.plain)
                                }
                                .frame(maxWidth: .infinity).padding(.top, 28)
                            }
                        }
                    }
                    .scrollIndicators(.never)
                    .padding(.horizontal, collapsed ? -11 : 0)
                    if collapsed { dockAdd }
                }
            }
            Spacer(minLength: 0)
            accountCard
        }
        .padding(.horizontal, collapsed ? 11 : WorkspaceDirectory.inset).padding(.bottom, 10)
        .frame(maxHeight: .infinity)
        .modifier(AgentSheetsHost(workspace: workspace))
        .sheet(item: $groupTarget) { NativeGroupPanel(workspace: workspace, target: $0) }
        .sheet(isPresented: $showCreateHub, onDismiss: {
            if let id = pendingCreatedGroupID {
                pendingCreatedGroupID = nil
                groupTarget = NativeGroupTarget(id: id)
            }
        }) {
            CreateHubSheet(workspace: workspace, initialMode: .menu) { id in
                ui.page = .conversation
                preferences.selectedAgentID = id
                workspace.select(id)
            } onGroupCreated: { id in
                pendingCreatedGroupID = id
            }
        }
        .task(id: ui.railOpen) {
            guard ui.railOpen, focusSearchOnOpen else { return }
            focusSearchOnOpen = false
            try? await Task.sleep(for: .milliseconds(80))
            guard !Task.isCancelled, !ui.agentsVisible else { return }
            searchFocused = true
        }
        #if DEBUG
        .task { await runAgentDebugCommands(workspace: workspace, ui: ui, preferences: preferences) }
        #endif
    }

    // MARK: Top

    private var topBar: some View {
        HStack(spacing: 6) {
            if !collapsed {
                modeSwitcher
                Spacer(minLength: 0)
                if !ui.agentsVisible {
                    addMenu.disabled(workspace.state == nil)
                }
            }
            roundButton(collapsed ? "sidebar.left" : "sidebar.leading", collapsed ? "展开左栏" : "收起左栏") { ui.railOpen.toggle() }
                .accessibilityIdentifier("rail-toggle")
        }
        .frame(maxWidth: .infinity, alignment: collapsed ? .center : .leading)
        .workspaceHeaderRow(leading: collapsed ? 0 : 4, trailing: 0)
    }

    /// Single-brand one-click mode switcher aligned with Windows/Web (`ModeSwitcher.tsx`).
    private var agentWaitingCount: Int {
        max(workspace.state?.cliAgents?.waiting ?? 0, agents.waitingCount)
    }

    private var modeSwitcher: some View {
        let isAgent = ui.agentsVisible
        let waiting = isAgent ? 0 : agentWaitingCount
        let nextLabel = isAgent ? "NexBot" : "NexAgent"
        return Button { ui.toggleMode() } label: {
            HStack(spacing: 8) {
                BrandMark(size: 28, agent: isAgent)
                    .overlay(alignment: .topTrailing) {
                        if waiting > 0 {
                            Text(waiting > 99 ? "99+" : "\(waiting)")
                                .font(.system(size: 10, weight: .bold)).foregroundStyle(.white)
                                .padding(.horizontal, 4).frame(minWidth: 17, minHeight: 17)
                                .background(Theme.brand, in: Capsule())
                                .fixedSize().offset(x: 5, y: -6)
                        }
                    }
                Text(isAgent ? "NexAgent" : "NexBot")
                    .font(.system(size: 15.5, weight: .bold))
                    .foregroundStyle(isAgent ? Theme.nexAgentInk : Theme.foreground)
                    .lineLimit(1).minimumScaleFactor(0.85)
            }
            .padding(.horizontal, 6).padding(.vertical, 4)
            .contentShape(Rectangle())
        }
        .plainActionFeedback()
        .help("切换到 \(nextLabel)")
        .accessibilityLabel("切换到 \(nextLabel)")
        .disabled(workspace.state == nil)
    }

    private var modeToggleCollapsed: some View {
        let waiting = ui.agentsVisible ? 0 : agentWaitingCount
        return Button { ui.toggleMode() } label: {
            ZStack(alignment: .topTrailing) {
                BrandMark(size: 22, agent: !ui.agentsVisible)
                    .frame(width: 40, height: 36)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                if waiting > 0 {
                    Text(waiting > 99 ? "99+" : "\(waiting)")
                        .font(.system(size: 9, weight: .bold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 4).padding(.vertical, 1)
                        .background(Theme.brand, in: Capsule())
                        .offset(x: 4, y: -4)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(ui.agentsVisible ? "切换到 NexBot" : "切换到 NexAgent")
        .accessibilityLabel(ui.agentsVisible ? "切换到 NexBot" : "切换到 NexAgent")
        .disabled(workspace.state == nil)
        .padding(.bottom, 6)
    }

    private func roundButton(_ symbol: String, _ label: String, action: @escaping () -> Void) -> some View {
        RailRoundButton(symbol: symbol, label: label, action: action)
    }

    @ViewBuilder private var searchField: some View {
        if collapsed {
            Button { focusSearchOnOpen = !ui.agentsVisible; ui.railOpen = true } label: {
                Image(systemName: "magnifyingglass").font(.system(size: 14)).foregroundStyle(Theme.muted)
                    .frame(width: 40, height: 36).background(Theme.wash, in: RoundedRectangle(cornerRadius: 12, style: .continuous)).contentShape(Rectangle())
            }
            .buttonStyle(.plain).help("搜索会话记录").accessibilityLabel("搜索会话记录")
            .padding(.bottom, 6)
        } else {
            let shape = RoundedRectangle(cornerRadius: 12, style: .continuous)
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").font(.system(size: 12)).foregroundStyle(Theme.muted)
                TextField("搜索会话记录", text: Bindable(ui).contactSearch).textFieldStyle(.plain).font(.system(size: 12.5)).accessibilityLabel("搜索会话记录")
                    .focused($searchFocused)
                    .onChange(of: query) { if query.count > ConversationSearch.maxLength { ui.contactSearch = String(query.prefix(ConversationSearch.maxLength)) } }
                if !query.isEmpty {
                    Button { ui.contactSearch = "" } label: {
                        Image(systemName: "xmark.circle.fill").font(.system(size: 12)).foregroundStyle(Theme.muted).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain).help("清空搜索").accessibilityLabel("清空搜索")
                }
            }
            .padding(.horizontal, 12).frame(minHeight: WorkspaceDirectory.actionHeight)
            .background(searchFocused ? Theme.card : Theme.wash, in: shape)
            .overlay(shape.strokeBorder(searchFocused ? Theme.brand : .clear, lineWidth: 1))
            .overlay(shape.stroke(searchFocused ? Theme.brandSoft : .clear, lineWidth: 3))
            .padding(.bottom, WorkspaceDirectory.gap)
        }
    }

    // MARK: Contacts

    @ViewBuilder private func section(_ title: String, _ bots: [Bot], showHeader: Bool) -> some View {
        if !bots.isEmpty {
            if !collapsed && showHeader {
                Text(title).font(.system(size: 11)).foregroundStyle(Theme.muted)
                    .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 10).padding(.top, 8).padding(.bottom, 2)
            }
            ForEach(bots) { bot in
                let selected = ui.page == .conversation && workspace.selectedBotID == bot.id
                Button {
                    ui.page = .conversation
                    preferences.selectedAgentID = bot.id
                    workspace.showLatest(botID: bot.id)
                    workspace.select(bot.id)
                } label: {
                    if collapsed {
                        DockRow(bot: bot, appearance: workspace.appearance(bot), state: workspace.companionState(bot.id), selected: selected)
                    } else {
                        ContactRow(bot: bot, workspace: workspace, appearance: workspace.appearance(bot), state: workspace.companionState(bot.id),
                                   phrase: workspace.state?.workingPhrase(botID: bot.id) ?? "",
                                   selected: selected)
                    }
                }
                .buttonStyle(.plain)
                .help(collapsed ? bot.name : "")
                .accessibilityLabel(bot.name)
                .accessibilityAddTraits(selected ? .isSelected : [])
            }
        }
    }

    private var addMenu: some View {
        Button { showCreateHub = true } label: {
            Image(systemName: "plus").font(.system(size: 15)).foregroundStyle(Theme.foreground)
                .frame(width: 40, height: 40)
                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.muted.opacity(0.55), style: StrokeStyle(lineWidth: 1, dash: [3, 3])))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("新建").accessibilityLabel("新建")
    }

    private var dockAdd: some View {
        addMenu.disabled(workspace.state == nil)
        .padding(.top, 4).padding(.bottom, 6)
    }

    private var accountCard: some View {
        Button { ui.accountMenuOpen.toggle() } label: {
            HStack(spacing: 10) {
                PersonAvatar(initial: workspace.account?.initial ?? "N", size: 30, agentMode: ui.agentsVisible)
                if !collapsed {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(accountName).font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(ui.agentsVisible ? Theme.nexAgentInk : Theme.foreground)
                            .lineLimit(1)
                        if workspace.connection != .connected { Text("正在重新连接…").font(.system(size: 10)).foregroundStyle(Theme.muted) }
                    }
                    Spacer()
                    Image(systemName: ui.accountMenuOpen ? "chevron.down" : "chevron.up").font(.system(size: 11, weight: .medium)).foregroundStyle(Theme.muted)
                }
            }
            .frame(maxWidth: .infinity, alignment: collapsed ? .center : .leading)
            .padding(.horizontal, collapsed ? 0 : 8).frame(height: 46)
            .background(ui.accountMenuOpen ? Theme.wash : .clear, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.top, 4)
        .accessibilityLabel("账号菜单")
    }

    private var accountName: String { workspace.account?.displayName ?? "NexorAI 账号" }
}

private struct WorkspaceRailButton: View {
    let title: String
    let symbol: String
    let active: Bool
    let collapsed: Bool
    var summary: TodoSummary? = nil
    let action: () -> Void
    @Environment(\.colorScheme) private var scheme
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 12, style: .continuous)
        let count = summary?.total ?? 0
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: symbol).font(.system(size: 16, weight: .medium)).frame(width: 20)
                    .overlay(alignment: .topTrailing) {
                        if collapsed, let summary, summary.attention {
                            TodoCountBadge(count: summary.total, attention: true)
                                .fixedSize().offset(x: 10, y: -8)
                        }
                    }
                if !collapsed {
                    Text(title).font(.system(size: 13, weight: active ? .semibold : .medium)).lineLimit(1)
                    Spacer(minLength: 0)
                    if let summary { TodoCountBadge(count: summary.total, attention: summary.attention).fixedSize() }
                }
            }
            .foregroundStyle(active ? Theme.brandInk : Theme.foreground)
            .padding(.horizontal, collapsed ? 0 : 6)
            .frame(maxWidth: .infinity, minHeight: WorkspaceDirectory.navigationHeight)
            .background {
                if active {
                    if scheme == .dark {
                        shape.fill(Theme.sidebarAccent).overlay(shape.strokeBorder(Theme.brand.opacity(0.32), lineWidth: 1))
                    } else {
                        shape.fill(Theme.card).overlay(shape.strokeBorder(Theme.border, lineWidth: 1))
                            .shadow(color: Theme.shadowInk.opacity(0.05), radius: 6, y: 2)
                    }
                } else if hovering {
                    shape.fill(Theme.wash)
                }
            }
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .help(collapsed ? title : "")
        .accessibilityLabel(count > 0 ? "\(title)，\(count) 项需要处理" : title)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
}

/// Round rail buttons turn to a soft wash on hover.
private struct RailRoundButton: View {
    let symbol: String
    let label: String
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 14)).foregroundStyle(Theme.foreground)
                .frame(width: 30, height: 30)
                .background(hovering ? Theme.wash : .clear, in: Circle())
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .help(label).accessibilityLabel(label)
    }
}

/// A new search starts when the text changes or the account's history generation does (Core restarted, privacy reset).
private struct SearchIdentity: Hashable {
    let query: String
    let coreID: String?, bootID: String?, privacyEpoch: Int?
    init(query: String, sync: SyncIdentity?) {
        self.query = query; coreID = sync?.coreId; bootID = sync?.bootId; privacyEpoch = sync?.privacyEpoch
    }
}

struct ContactRow: View {
    let bot: Bot
    let workspace: WorkspaceStore
    let appearance: AgentAppearance
    let state: CompanionState
    let phrase: String
    let selected: Bool
    @Environment(ContactPreferences.self) private var preferences
    @Environment(\.colorScheme) private var scheme
    @State private var hovering = false

    private var hasLifecycleMenu: Bool { bot.row.int("memory_epoch") != nil }

    var body: some View {
        HStack(spacing: 10) {
            // Sidebar contacts move only while thinking or working; idle and approval stay still.
            AgentAvatar(appearance: appearance, state: state, size: 40, animated: preferences.motionEnabled && (state == .thinking || state == .working))
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(bot.name).font(.system(size: 13, weight: .semibold)).lineLimit(1)
                    Spacer(minLength: 4)
                    ZStack(alignment: .trailing) {
                        if let at = bot.lastMessageAt {
                            Text(TimeFormat.formatShortTime(at)).font(.system(size: 10.5).monospacedDigit()).foregroundStyle(Theme.muted).fixedSize()
                                .opacity(hovering && hasLifecycleMenu ? 0 : 1)
                        }
                        if hasLifecycleMenu {
                            AssistantActionsMenu(workspace: workspace, bot: bot)
                                .frame(height: 18)
                                .opacity(hovering ? 1 : 0)
                                .allowsHitTesting(hovering)
                        }
                    }
                }
                HStack(spacing: 6) {
                    if !phrase.isEmpty {
                        Text(phrase).font(.system(size: 11.5)).foregroundStyle(Theme.brand).lineLimit(1)
                    } else {
                        Text(Self.preview(bot)).font(.system(size: 11.5)).foregroundStyle(Theme.muted).lineLimit(1)
                    }
                    Spacer(minLength: 4)
                    if bot.unreadCount > 0 {
                        Text(bot.unreadCount > 99 ? "99+" : "\(bot.unreadCount)")
                            .font(.system(size: 10, weight: .bold)).foregroundStyle(Theme.primaryForeground)
                            .frame(minWidth: 18, minHeight: 18).padding(.horizontal, bot.unreadCount > 9 ? 4 : 0)
                            .background(Theme.brand, in: Capsule())
                            .accessibilityLabel("\(bot.unreadCount) 条未读")
                    }
                }
            }
        }
        .padding(.horizontal, 8).padding(.vertical, 9)
        .background {
            let shape = RoundedRectangle(cornerRadius: 14, style: .continuous)
            if selected {
                if scheme == .dark {
                    shape.fill(Theme.sidebarAccent)
                        .overlay(shape.strokeBorder(Theme.brand.opacity(0.32), lineWidth: 1))
                } else {
                    shape.fill(Theme.card)
                        .overlay(shape.strokeBorder(Theme.border, lineWidth: 1))
                        .shadow(color: Theme.shadowInk.opacity(0.055), radius: 8, y: 3)
                }
            } else if hovering {
                shape.fill(Theme.wash)
            }
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
    }

    /// Port of the web contact preview: last message, else the instructions, else 开始一段对话.
    static func preview(_ bot: Bot) -> String {
        if let text = bot.lastMessage, !text.isEmpty {
            let preview = AttachmentLink.preview(text)
            if !preview.isEmpty { return preview }
        }
        if !bot.instructions.isEmpty { return bot.instructions.replacingOccurrences(of: "\n", with: " ") }
        return "开始一段对话"
    }
}

/// The collapsed rail: only the avatar, an accent bar on the selected Agent and a dot when there are unread messages.
struct DockRow: View {
    let bot: Bot
    let appearance: AgentAppearance
    let state: CompanionState
    let selected: Bool
    @Environment(ContactPreferences.self) private var preferences
    @State private var hovering = false

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 15, style: .continuous)
        ZStack(alignment: .leading) {
            AgentAvatar(appearance: appearance, state: state, size: 40, animated: preferences.motionEnabled && (state == .thinking || state == .working))
                .padding(5)
                .background { if selected { shape.fill(Theme.glassStrong).overlay(shape.strokeBorder(Theme.glassEdge)) } else if hovering { shape.fill(Theme.wash) } }
                .overlay(alignment: .topTrailing) {
                    if bot.unreadCount > 0 {
                        Circle().fill(Theme.identityAccent).frame(width: 9, height: 9)
                            .overlay(Circle().strokeBorder(Theme.card, lineWidth: 2)).padding(.top, 5).padding(.trailing, 7)
                            .accessibilityLabel("\(bot.unreadCount) 条未读")
                    }
                }
                .frame(maxWidth: .infinity)
            if selected {
                Capsule().fill(Theme.identityAccent).frame(width: 3, height: 22).padding(.leading, 0)
            }
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
    }
}
