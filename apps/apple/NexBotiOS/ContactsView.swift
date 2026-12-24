import SwiftUI
import UIKit
import NexClientKit

struct ContactsView: View {
    let model: AppModel
    let workspace: WorkspaceStore
    let agents: CliAgentsModel
    @Bindable var nav: Navigation
    @Environment(ContactPreferences.self) private var preferences
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.defaultMinListRowHeight) private var minimumRowHeight
    @Environment(\.scenePhase) private var scenePhase
    @State private var query = ""
    @State private var groupSearch = GroupSearch()
    @State private var searchOpen = false
    @FocusState private var searchFocused: Bool
    @State private var showCreate = false
    @State private var showCreateHub = false
    @State private var pendingCreatedBotID: String?
    @State private var pendingCreatedGroupID: String?
    @State private var errorText: String?
    @State private var agentComposing: AgentNewTarget?
    @State private var agentTimeline = false
    @State private var agentBoard = false
    @State private var agentAutoFocusKey: CliSessionKey?

    private var groups: (pinned: [Bot], rest: [Bot]) { preferences.groups(of: workspace.bots) }
    private var trimmedQuery: String { query.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var searching: Bool { !trimmedQuery.isEmpty }
    /// Keep the phone header in landscape. Only regular-width tablets use the sidebar.
    private var isWide: Bool { sizeClass == .regular && UIDevice.current.userInterfaceIdiom != .phone }
    // The library supplies its own shelf navigation / outline, including on iPad.
    private var isSplit: Bool { isWide && !nav.path.contains(.library) }
    // The sheet keeps the detail mounted. Its chat and topics must stop advancing read positions.
    private var detailPhase: ScenePhase { nav.groupTarget == nil ? scenePhase : .inactive }
    private var totalBotUnread: Int { workspace.bots.reduce(0) { $0 + max(0, $1.unreadCount) } }

    var body: some View {
        Group {
            if isWide {
                if isSplit {
                    NavigationSplitView {
                        wideSidebar
                            .background(Theme.sidebar.ignoresSafeArea())
                            .toolbar(.hidden, for: .navigationBar)
                            .safeAreaInset(edge: .top, spacing: 0) {
                                if hasDirectory, let notice = workspace.notice { NoticeBanner(text: notice) }
                            }
                    } detail: {
                        NavigationStack(path: $nav.path) {
                            splitDetailRoot
                                .navigationDestination(for: Navigation.Route.self) { route in
                                    nav.destination(for: route, model: model, workspace: workspace, agents: agents)
                                }
                        }
                        .environment(\.scenePhase, detailPhase)
                    }
                } else {
                    NavigationStack(path: $nav.path) {
                        splitDetailRoot
                            .navigationDestination(for: Navigation.Route.self) { route in
                                nav.destination(for: route, model: model, workspace: workspace, agents: agents)
                            }
                    }
                }
            } else {
                // Use separate stacks so switching tabs does not lay out a long
                // chat again. Drop hidden Agent views to release PTYs and observers.
                TabView(selection: Binding(get: { nav.rootTab }, set: { tab in
                    if tab != nav.rootTab { searchOpen = false; query = ""; nav.selectTab(tab) }
                })) {
                    phoneStack(.bot).tag(Navigation.RootTab.bot)
                    ForEach([Navigation.RootTab.agent, .me], id: \.self) { tab in
                        Group {
                            if nav.rootTab == tab {
                                phoneStack(tab).id(nav.stackID)
                            } else {
                                Color.clear.toolbar(.hidden, for: .tabBar)
                            }
                        }
                        .tag(tab)
                    }
                }
                .tabViewStyle(.automatic)
                .overlay {
                    if UIDevice.current.userInterfaceIdiom == .phone {
                        PhoneWaitingHost(nav: nav, agents: agents, workspace: workspace)
                    }
                }
            }
        }
        .onChange(of: nav.missingConversation) { _, missing in
            if missing { nav.selectTab(nav.rootTab) }
        }
        .onChange(of: isWide, initial: true) { wasWide, wide in
            nav.regularWidth = wide
            if wide && nav.rootTab == .me { nav.rootTab = .bot }
            // The same chat is a pushed page on compact widths and the root
            // of the detail column on iPad. Keep one copy when resizing.
            if nav.rootTab == .bot, !nav.path.contains(.library) {
                if wide, case .chat(let id)? = nav.path.first {
                    preferences.selectedAgentID = id
                    workspace.select(id)
                    nav.path.removeFirst()
                } else if wasWide && !wide, let id = workspace.selectedBotID,
                          workspace.bot(id) != nil, !nav.path.contains(.chat(id)) {
                    nav.path.insert(.chat(id), at: 0)
                }
            }
        }
        .onChange(of: agents.pendingNavigationKey) { _, pending in
            guard isWide, let pending else { return }
            agents.pendingNavigationKey = nil
            agentComposing = nil
            agentTimeline = false
            agentBoard = false
            nav.path = []
            agents.select(pending)
        }
        .onChange(of: agents.selectedKey) { previous, next in
            guard isWide, CliLaunches.isLaunchKey(previous), agentAutoFocusKey == previous else { return }
            agentAutoFocusKey = next
        }
        .sheet(isPresented: $nav.showMenu) {
            if isWide {
                AccountMenu(model: model, nav: nav)
            } else {
                MeView(model: model, workspace: workspace, agents: agents, asSheet: true)
            }
        }
        .sheet(item: $nav.groupTarget) { NativeGroupPanel(workspace: workspace, target: $0) }
        .sheet(isPresented: $showCreateHub, onDismiss: {
            if let id = pendingCreatedGroupID {
                pendingCreatedGroupID = nil
                nav.groupTarget = NativeGroupTarget(id: id)
            } else {
                openCreatedBot()
            }
        }) {
            CreateHubSheet(workspace: workspace, initialMode: .menu) { id in
                pendingCreatedBotID = id
            } onGroupCreated: { id in
                pendingCreatedGroupID = id
            }
        }
        .sheet(isPresented: $showCreate, onDismiss: openCreatedBot) {
            AgentEditorSheet(workspace: workspace) { id in
                pendingCreatedBotID = id
            }
        }
        .errorAlert($errorText)
        #if DEBUG
        .task { UIDebug.shared.start() }
        #endif
        .debugCommand { command, arg in
            switch command {
            case "createagent": showCreate = true
            case "search": query = arg
            case "pinfirst": if let id = workspace.bots.first?.id { preferences.togglePin(id) }
            case "pinlast": if let id = workspace.bots.last?.id { preferences.togglePin(id) }
            default: break
            }
        }
    }

    private var wideSidebar: some View {
        let isAgent = nav.rootTab == .agent
        let canViewTimeline = false
        return VStack(spacing: 0) {
            HStack(spacing: 8) {
                RootSidebarModeSwitch(
                    active: nav.rootTab,
                    botUnread: totalBotUnread,
                    agentWaiting: agentWaitingCount
                ) { mode in
                    if mode == .agent && nav.rootTab == .agent {
                        agentComposing = nil; agentTimeline = false; agentBoard = false
                    }
                    nav.selectTab(mode)
                }
                if !isAgent {
                    createButton
                }
            }
            .frame(minHeight: 44)
            .padding(.horizontal, WorkspaceDirectory.inset)
            .padding(.vertical, WorkspaceDirectory.gap)

            if isAgent {
                AgentSessionList(
                    model: agents,
                    selected: agentComposing == nil && !(canViewTimeline && agentTimeline) && !agentBoard ? agents.selectedKey : nil,
                    onSelect: { key in
                        agentTimeline = false; agentBoard = false; agentComposing = nil
                        agentAutoFocusKey = nil; nav.path = []; agents.select(key)
                    },
                    onCreate: {
                        agentTimeline = false; agentBoard = false; nav.path = []
                        agentComposing = AgentNewTarget(session: agents.selected)
                    },
                    onNew: { deviceId, cwd in
                        agentTimeline = false; agentBoard = false; nav.path = []
                        agentComposing = AgentNewTarget(deviceId: deviceId, cwd: cwd)
                    },
                    onTimeline: canViewTimeline ? {
                        agentComposing = nil; agentBoard = false; nav.path = []
                        agentTimeline = true
                    } : nil,
                    timelineSelected: canViewTimeline && agentTimeline && agentComposing == nil,
                    onBoard: {
                        agentComposing = nil; agentTimeline = false; nav.path = []
                        agentBoard = true
                    },
                    boardSelected: agentBoard && agentComposing == nil,
                    shortcutsEnabled: agentComposing == nil && nav.path.isEmpty,
                    directoryCache: nav.agentDirectory
                )
            } else {
                botDirectoryBody
            }

            Divider().overlay(Theme.hairline)
            wideAccountRow
        }
    }

    private var wideAccountRow: some View {
        HStack(spacing: 8) {
            Button { nav.showMenu = true } label: {
                HStack(spacing: 10) {
                    UserAvatar(workspace: workspace, size: 28, connected: workspace.connection == .connected)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(accountName(workspace))
                            .font(Theme.font(14, weight: .medium))
                            .foregroundStyle(Theme.foreground)
                            .lineLimit(1)
                        if workspace.connection != .connected {
                            Text("正在重新连接…")
                                .font(Theme.font(12))
                                .foregroundStyle(Theme.muted)
                                .lineLimit(1)
                        }
                    }
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 8).padding(.vertical, 6)
                .contentShape(Rectangle())
            }
            .iosTonePress(.row)
            .accessibilityLabel("\(accountName(workspace))，账号菜单")

            Button { nav.openSettings() } label: {
                Image(systemName: "gearshape")
                    .font(.system(size: 15, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 34, height: 34)
                    .contentShape(Rectangle()).hitSlop()
            }
            .iosTonePress(.icon)
            .accessibilityLabel("设置")
        }
        .padding(.horizontal, 8).padding(.vertical, 8)
    }

    @ViewBuilder private var botDirectoryBody: some View {
        searchField
            .padding(.horizontal, WorkspaceDirectory.inset).padding(.bottom, WorkspaceDirectory.gap)
            .disabled(workspace.state == nil)
        VStack(spacing: 0) {
            Button { nav.selectedTodo = nil; nav.push(.todos) } label: {
                HStack {
                    FeltTaskMark(size: 21, tone: .bot)
                    Text("待办")
                    Spacer(minLength: 8)
                    if let summary = workspace.state?.todoSummary {
                        TodoCountBadge(count: summary.total, attention: summary.attention)
                    }
                }
                .padding(.horizontal, 12)
                .frame(maxWidth: .infinity, minHeight: WorkspaceDirectory.navigationHeight, alignment: .leading)
                .contentShape(Rectangle())
            }
            Divider().overlay(Theme.hairline).padding(.horizontal, 12)
            Button { nav.push(.library) } label: {
                HStack(spacing: 8) {
                    FeltLibraryMark(size: 23)
                    Text("知识库")
                }
                .padding(.horizontal, 12)
                .frame(maxWidth: .infinity, minHeight: WorkspaceDirectory.navigationHeight, alignment: .leading)
                .contentShape(Rectangle())
            }
        }
        .iosTonePress(.row).font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.foreground)
        .padding(.horizontal, WorkspaceDirectory.inset).padding(.bottom, WorkspaceDirectory.gap)
        .disabled(workspace.state == nil)
        content
    }

    // Push only once the sheet has finished dismissing. Otherwise the stack
    // and the sheet animate at the same time and can expose the old chat.
    private func openCreatedBot() {
        guard let id = pendingCreatedBotID else { return }
        pendingCreatedBotID = nil
        guard workspace.bot(id) != nil else {
            errorText = "助手已创建，列表尚未同步，请稍后刷新。"
            return
        }
        workspace.select(id)
        preferences.selectedAgentID = id
        if isSplit { nav.path = [] } else { nav.openChat(id) }
    }

    private func phoneStack(_ tab: Navigation.RootTab) -> some View {
        NavigationStack(path: nav.phonePath(tab)) {
            VStack(spacing: 0) {
                phoneHeader(tab)
                sidebarColumn(for: tab)
            }
            .background(Theme.sidebar.ignoresSafeArea())
            // Both sides of an interactive pop must agree about the system bar.
            // Workspace switching already lives in phoneHeader.
            .toolbar(.hidden, for: .navigationBar, .tabBar)
            .navigationDestination(for: Navigation.Route.self) { route in
                nav.destination(for: route, model: model, workspace: workspace, agents: agents)
                    .environment(\.scenePhase, detailPhase)
                    .toolbar(.hidden, for: .tabBar)
            }
            .safeAreaInset(edge: .top, spacing: 0) {
                if hasDirectory, let notice = workspace.notice { NoticeBanner(text: notice) }
            }
            .safeAreaInset(edge: .bottom, spacing: 0) {
                if tab != .me && !nav.showMenu && !searchOpen {
                    VStack(spacing: 0) {
                        if UIDevice.current.userInterfaceIdiom == .phone && !searching && !showCreate && !showCreateHub && errorText == nil {
                            WaitingBarHost(agents: agents, workspace: workspace, nav: nav, tab: tab)
                        }
                        Group {
                            if AgentSessionLayout.isPhone {
                                PhoneListSwitch(agent: tab == .agent, unread: totalBotUnread) { agent in
                                    if agent != (tab == .agent) { nav.selectTab(agent ? .agent : .bot) }
                                }
                                .chatFeedback(.selection, trigger: tab)
                            } else {
                                PhoneWorkspaceSwitch(active: tab, botUnread: totalBotUnread, agentWaiting: agentWaitingCount) {
                                    if $0 != tab { nav.selectTab($0) }
                                }
                            }
                        }
                        .padding(.horizontal, 16)
                        .padding(.top, 10)
                    }
                    .padding(.bottom, 10)
                    .frame(maxWidth: .infinity)
                    .background(
                        LinearGradient(
                            colors: [Theme.sidebar.opacity(0), Theme.sidebar.opacity(0.85), Theme.sidebar],
                            startPoint: .top,
                            endPoint: .bottom
                        )
                        .ignoresSafeArea(edges: .bottom)
                        .allowsHitTesting(false)
                    )
                }
            }
        }
        .toolbar(.hidden, for: .tabBar)
        .toolbarBackground(.hidden, for: .tabBar)
    }

    @ViewBuilder private func sidebarColumn(for tab: Navigation.RootTab) -> some View {
        switch tab {
        case .me:
            MeView(model: model, workspace: workspace, agents: agents)
        case .agent:
            VStack(spacing: 0) {
                AgentSessionsView(model: agents, workspace: workspace, directoryCache: nav.agentDirectory, openModelSettings: { nav.openSettings(.model) }) { id in
                    workspace.select(id)
                    preferences.selectedAgentID = id
                    nav.openChat(id)
                }
            }
        case .bot:
            VStack(spacing: 0) {
                phoneBotToolbar
                    .padding(.horizontal, WorkspaceDirectory.inset).padding(.vertical, 2)
                    .disabled(workspace.state == nil)
                content
            }
        }
    }

    private var effectiveSelectedBotID: String? {
        preferences.selectedAgentID.flatMap { workspace.bot($0)?.id }
            ?? workspace.selectedBotID.flatMap { workspace.bot($0)?.id }
            ?? workspace.bots.first?.id
    }

    @ViewBuilder private var splitDetailRoot: some View {
        if nav.rootTab == .agent {
            splitAgentDetail
        } else {
            if !hasDirectory || (workspace.bots.isEmpty && workspace.connection != .connected) {
                connectionStatus
            } else if let id = effectiveSelectedBotID {
                if id == workspace.financeBotID {
                    if let topicID = nav.openTopics[id] {
                        FinanceTopicsView(
                            workspace: workspace,
                            botID: id,
                            conversationID: topicID,
                            embeddedInChat: true,
                            onOpenDetail: { nav.openAgentDetail(id) },
                            onBackToChat: { nav.closeTopic(botID: id) },
                            onSelectTopic: { nav.openTopic(botID: id, topicID: $0) }
                        )
                        .id("\(id):\(topicID)")
                    } else {
                        FinanceTopicsView(workspace: workspace, botID: id, onOpenDetail: { nav.openAgentDetail(id) })
                            .id(id)
                    }
                } else {
                    ChatView(workspace: workspace, botID: id)
                        .id(id)
                }
            } else {
                welcome
            }
        }
    }

    @ViewBuilder private var splitAgentDetail: some View {
        let canViewTimeline = false
        Group {
            if let target = agentComposing {
                AgentNewSessionPage(model: agents, client: workspace.client, target: target) { key in
                    agentComposing = nil
                    agentAutoFocusKey = key
                    agents.select(key)
                }
                .id(target.id)
            } else if canViewTimeline && agentTimeline {
                AgentTimelineView(model: agents, client: workspace.client, openModelSettings: {
                    nav.openSettings(.model)
                }) { key in
                    agentTimeline = false
                    agents.select(key)
                }
                .navigationTitle("时间线")
                .navigationBarTitleDisplayMode(.inline)
            } else if agentBoard {
                AgentTaskBoardView(model: agents, storageScope: workspace.sync?.coreId) { key in
                    agentBoard = false
                    agents.select(key)
                }
                .navigationTitle("任务")
                .navigationBarTitleDisplayMode(.inline)
            } else if let key = agents.selectedKey, agents.selected != nil {
                AgentSessionDetail(
                    model: agents,
                    workspace: workspace,
                    key: key,
                    autoFocusComposer: agentAutoFocusKey == key,
                    openAssistant: { id in
                        nav.rootTab = .bot
                        workspace.select(id)
                        preferences.selectedAgentID = id
                        nav.path = []
                    }
                ) { next in
                    agents.select(next)
                }
                .id(agents.logicalSessionIdentity(for: key))
            } else {
                VStack(spacing: 12) {
                    BrandMark(size: 40, agent: true)
                    Text("NexAgent").font(Theme.font(18, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                    Text("选择一个会话或新建会话").font(Theme.font(13.5)).foregroundStyle(Theme.nexAgentMuted)
                    Button {
                        guard let device = agents.devices.first(where: \.online) else { return }
                        agentComposing = AgentNewTarget(deviceId: device.id, cwd: nil)
                    } label: {
                        Label("新建会话", systemImage: "plus")
                            .font(Theme.font(13, weight: .semibold))
                            .padding(.horizontal, 16).padding(.vertical, 8)
                            .background(Theme.nexAgentSolid, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .foregroundStyle(Theme.primaryForeground)
                    }
                    .buttonStyle(.plain)
                    .disabled(!agents.devices.contains(where: \.online))
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .background(Theme.nexAgentCanvas.ignoresSafeArea())
        .toolbar(.visible, for: .navigationBar)
    }

    /// The live snapshot, or the list saved by the last visit while the first snapshot is on its way.
    private var hasDirectory: Bool { workspace.state != nil || !workspace.bots.isEmpty }

    private var connectionStatus: some View {
        VStack(spacing: 12) {
            ProgressView()
            Text(workspace.notice ?? "正在连接…").font(.footnote).foregroundStyle(Theme.muted)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder private var content: some View {
        if hasDirectory || isSplit {
            list
        } else {
            connectionStatus
        }
    }

    private var list: some View {
        let groups = searching ? (pinned: [], rest: []) : groups
        let labelInset = WorkspaceDirectory.inset + WorkspaceDirectory.labelInset
        return List {
            // Groups share the heading's row: with none, a row of their own still took the list's minimum row height.
            VStack(alignment: .leading, spacing: 0) {
                if !AgentSessionLayout.isPhone {
                    HStack {
                        Text("助手").font(.footnote).foregroundStyle(Theme.muted)
                        Spacer()
                        if hasDirectory {
                            Text("\(workspace.bots.count)").font(.footnote.monospacedDigit()).foregroundStyle(Theme.muted)
                        }
                    }
                    .frame(minHeight: WorkspaceDirectory.labelHeight)
                }
                if hasDirectory {
                    if UIDevice.current.userInterfaceIdiom != .phone && workspace.pendingApprovalCount > 0 { approvalBanner.padding(.bottom, 8) }
                    NativeGroupRows(workspace: workspace, query: trimmedQuery) { nav.groupTarget = $0 }.padding(.top, 2)
                }
            }
            .listRowInsets(EdgeInsets(top: 0, leading: labelInset, bottom: 4, trailing: labelInset)).plainRow()
            if searching && hasDirectory {
                ConversationSearchRows(workspace: workspace, query: trimmedQuery) { match in
                    preferences.selectedAgentID = match.botID
                    nav.closeTopic(botID: match.botID)
                    workspace.openSearchResult(match)
                    nav.openChat(match.botID)
                }
                .id(SearchIdentity(query: trimmedQuery, sync: workspace.sync))
            } else {
                if !isSplit && groups.pinned.isEmpty && groups.rest.isEmpty {
                    welcome.plainRow()
                }
                if !groups.pinned.isEmpty { section("置顶", groups.pinned, showHeader: true) }
                if !groups.rest.isEmpty { section("我的助手", groups.rest, showHeader: false) }
            }
        }
        .listStyle(.plain)
        .environment(\.defaultMinListRowHeight, AgentSessionLayout.isPhone ? 0 : minimumRowHeight)
        .environment(groupSearch)
        .scrollContentBackground(.hidden)
        .refreshable { await workspace.refresh() }
    }

    @ViewBuilder private func section(_ title: String, _ bots: [Bot], showHeader: Bool) -> some View {
        let selectedID = effectiveSelectedBotID
        if showHeader {
            Text(title).font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
                .listRowInsets(EdgeInsets(top: 8, leading: 22, bottom: 2, trailing: 22)).plainRow()
        }
        ForEach(bots) { bot in
            Button {
                preferences.selectedAgentID = bot.id
                nav.closeTopic(botID: bot.id)
                workspace.showLatest(botID: bot.id)
                workspace.select(bot.id)
                if isSplit { nav.path = [] } else { nav.push(.chat(bot.id)) }
            } label: {
                ContactRow(bot: bot, workspace: workspace)
                    .background {
                        if UIDevice.current.userInterfaceIdiom != .phone && selectedID == bot.id {
                            let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
                            shape.fill(Theme.selectedRow).overlay(shape.strokeBorder(Theme.border, lineWidth: 1))
                        }
                    }
            }
            .iosTonePress(.row)
            .overlay(alignment: .leading) {
                if bot.isExternalBot {
                    ExternalBotDeviceMenu(workspace: workspace, botID: bot.id, onOpenDevices: { nav.openDevices() }) {
                        Color.clear.frame(width: 56, height: 56).contentShape(Rectangle())
                    }
                }
            }
            .overlay(alignment: .topTrailing) {
                if bot.row.int("memory_epoch") != nil { AssistantActionsMenu(workspace: workspace, bot: bot).padding(.trailing, 6) }
            }
            .listRowInsets(EdgeInsets(top: 3, leading: 12, bottom: 3, trailing: 12)).plainRow()
            .swipeActions(edge: .leading) {
                pinButton(bot).tint(Theme.primary).foregroundStyle(Theme.primaryForeground)
            }
            .contextMenu {
                pinButton(bot)
                if workspace.state != nil && RemoteNotifications.shared.masterEnabled {
                    let on = RemoteNotifications.shared.isBotReplyEnabled(bot.id)
                    let isAllMode = RemoteNotifications.shared.preference.replyScope == .all
                    Button { RemoteNotifications.shared.toggleBotReply(bot.id) } label: {
                        Label(
                            on ? "静音回复提醒" : (isAllMode ? "恢复回复提醒" : "开启回复提醒"),
                            systemImage: on ? "bell.slash" : "bell"
                        )
                    }
                }
                Button { nav.openAgentDetail(bot.id) } label: { Label("助手详情", systemImage: "info.circle") }
            }
        }
    }

    private func pinButton(_ bot: Bot) -> some View {
        let pinned = preferences.isPinned(bot.id)
        return Button { preferences.togglePin(bot.id) } label: {
            Label(pinned ? "取消置顶" : "置顶联系人", systemImage: pinned ? "pin.slash" : "pin")
        }
    }

    /// 创建你的第一个助手.
    private var welcome: some View {
        VStack(spacing: 14) {
            Spacer()
            BrandMark(size: 56)
            Text("创建你的第一个助手").font(.title3.weight(.semibold))
            Button("创建助手") { showCreate = true }
                .buttonStyle(PillButtonStyle(primary: true)).padding(.top, 6)
            Spacer()
            Spacer()
        }
        .padding(.horizontal, 36)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func phoneHeader(_ tab: Navigation.RootTab) -> some View {
        HStack(spacing: 6) {
            Button { nav.showMenu = true } label: {
                UserAvatar(workspace: workspace, size: 36, connected: workspace.connection == .connected)
                    .frame(width: 44, height: 44).contentShape(Rectangle())
            }
            .iosTonePress(.icon)
            .accessibilityLabel("我的")
            if tab == .me {
                Text("我的")
                    .font(.system(size: 19, weight: .bold))
                    .padding(.leading, 2)
            } else {
                EditableNicknameView(
                    workspace: workspace,
                    font: .system(size: 16, weight: .semibold),
                    compact: true
                )
            }
            Spacer(minLength: 0)
            Group {
                if tab == .bot {
                    Button { showCreateHub = true } label: {
                        Image(systemName: AgentSessionLayout.isPhone ? "plus" : "square.and.pencil").frame(width: 44, height: 44)
                    }.accessibilityLabel("新建")
                } else if tab == .agent && agents.devices.contains(where: \.online) {
                    Button { nav.newSessionRequest += 1 } label: {
                        Image(systemName: "plus").frame(width: 44, height: 44)
                    }.accessibilityLabel("新建会话")
                } else if tab == .agent {
                    Button { nav.openDevices() } label: {
                        Image(systemName: "desktopcomputer").frame(width: 44, height: 44)
                    }.accessibilityLabel("设备")
                } else {
                    Color.clear.frame(width: 44, height: 44)
                }
            }
            .font(.system(size: 19, weight: .medium)).iosTonePress(.icon)
        }
        .foregroundStyle(Theme.foreground)
        .padding(.horizontal, 10).padding(.vertical, 5)
    }

    private var createButton: some View {
        Button { showCreateHub = true } label: {
            let shape = RoundedRectangle(cornerRadius: IOSToneRadius.md, style: .continuous)
            Image(systemName: "plus").font(.system(size: 16, weight: .medium)).foregroundStyle(Theme.foreground)
                .frame(width: 34, height: 34)
                .iosToneRaised(shape)
                .contentShape(shape).hitSlop()
        }
        .iosTonePress(.icon)
        .accessibilityLabel("新建")
    }

    private var agentWaitingCount: Int {
        // The live attention push is freshest; state carries it between stream connections; older Cores only report waiting.
        let summary = workspace.state?.cliAgents
        return agents.attentionNeedsYou ?? summary?.needsYou ?? max(summary?.waiting ?? 0, agents.waitingCount)
    }

    private var phoneBotToolbar: some View {
        Group {
            if searchOpen || searching {
                HStack(spacing: 8) {
                    HStack(spacing: 8) {
                        Image(systemName: "magnifyingglass").font(.system(size: 14)).foregroundStyle(Theme.muted)
                        TextField("搜索会话记录", text: $query)
                            .font(.body).submitLabel(.search)
                            .textInputAutocapitalization(.never).autocorrectionDisabled()
                            .focused($searchFocused)
                            .accessibilityLabel("搜索会话记录")
                            .onChange(of: query) { if query.count > ConversationSearch.maxLength { query = String(query.prefix(ConversationSearch.maxLength)) } }
                        if !query.isEmpty {
                            Button { query = ""; searchFocused = true } label: {
                                Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted)
                            }
                            .buttonStyle(.plain).accessibilityLabel("清空搜索")
                        }
                    }
                    .padding(.horizontal, 12).frame(minHeight: 38)
                    .background(Theme.secondary, in: Capsule())
                    .overlay(Capsule().strokeBorder(Theme.nexAgentBorder, lineWidth: 0.75))

                    Button("取消") {
                        searchOpen = false
                        query = ""
                        searchFocused = false
                    }
                    .font(.subheadline.weight(.medium)).foregroundStyle(Theme.muted)
                    .frame(minHeight: 38).contentShape(Rectangle())
                    .buttonStyle(.plain)
                }
            } else {
                HStack(spacing: 6) {
                    Button { nav.selectedTodo = nil; nav.push(.todos) } label: {
                        HStack(spacing: 6) {
                            FeltTaskMark(size: 21, tone: .bot)
                            Text("待办").fixedSize(horizontal: true, vertical: false)
                            if let summary = workspace.state?.todoSummary, summary.total > 0 {
                                TodoCountBadge(count: summary.total, attention: summary.attention)
                            }
                            if !AgentSessionLayout.isPhone {
                                Image(systemName: "chevron.right").font(.caption2.bold())
                                    .foregroundStyle(Theme.muted).accessibilityHidden(true)
                            }
                        }
                        .font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.foreground)
                        .padding(.horizontal, 12).padding(.vertical, 7)
                        .frame(minHeight: 44).contentShape(Rectangle())
                    }
                    .iosTonePress(.row)

                    Button { nav.push(.library) } label: {
                        HStack(spacing: 6) {
                            FeltLibraryMark(size: 23)
                            Text("知识库").fixedSize(horizontal: true, vertical: false)
                            if !AgentSessionLayout.isPhone {
                                Image(systemName: "chevron.right").font(.caption2.bold())
                                    .foregroundStyle(Theme.muted).accessibilityHidden(true)
                            }
                        }
                        .font(Theme.font(13, weight: .medium)).foregroundStyle(Theme.foreground)
                        .padding(.horizontal, 12).padding(.vertical, 7)
                        .frame(minHeight: 44).contentShape(Rectangle())
                    }
                    .iosTonePress(.row)

                    Spacer(minLength: 4)

                    Button {
                        searchOpen = true
                        searchFocused = true
                    } label: {
                        Image(systemName: "magnifyingglass").frame(width: 40, height: 40).contentShape(Circle())
                    }
                    .foregroundStyle(Theme.foreground)
                    .iosTonePress(.icon)
                    .accessibilityLabel("搜索会话记录")
                }
            }
        }
    }

    private var searchField: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted)
            TextField("搜索会话记录", text: $query)
                .textInputAutocapitalization(.never).autocorrectionDisabled()
                .accessibilityLabel("搜索会话记录")
                .onChange(of: query) { if query.count > ConversationSearch.maxLength { query = String(query.prefix(ConversationSearch.maxLength)) } }
            if !query.isEmpty {
                Button { query = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted) }
                    .buttonStyle(.plain).accessibilityLabel("清空搜索")
            }
        }
        .font(.subheadline)
        .padding(.horizontal, 12).frame(minHeight: WorkspaceDirectory.actionHeight)
        .iosToneInset(radius: IOSToneRadius.md)
    }

    private var approvalBanner: some View {
        let shape = RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous)
        return Button { nav.push(.approvals) } label: {
            HStack(spacing: 10) {
                Image(systemName: "checkmark.shield").foregroundStyle(Theme.approval)
                Text("\(workspace.pendingApprovalCount) 项待你批准").font(.subheadline.weight(.semibold).monospacedDigit())
                Spacer()
                Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 14).padding(.vertical, 12)
            .background(Theme.approvalSoft, in: shape)
            .overlay(shape.strokeBorder(Theme.approval.opacity(0.45), lineWidth: 0.5))
            .contentShape(shape)
        }
        .iosTonePress(.row)
    }
}

/// A new search starts when the text changes or the account's Core does (another Core or a restart).
private struct SearchIdentity: Hashable {
    let query: String
    let coreID: String?, bootID: String?
    init(query: String, sync: SyncIdentity?) {
        self.query = query; coreID = sync?.coreId; bootID = sync?.bootId
    }
}

extension View {
    /// A list row without separator, background or default chrome.
    func plainRow() -> some View { listRowSeparator(.hidden).listRowBackground(Color.clear) }
}

struct ContactRow: View {
    @Environment(Navigation.self) private var nav: Navigation?
    @Environment(\.dynamicTypeSize) private var typeSize
    let bot: Bot
    let workspace: WorkspaceStore

    var body: some View {
        let work = workspace.collaborationLine(.bot(bot.id))
        let pending = pendingApproval
        let phrase = pending ?? (work?.waiting == true ? work!.text : workspace.state?.workingPhrase(botID: bot.id).flatMap { $0.isEmpty ? nil : $0 } ?? work?.text ?? "")
        HStack(spacing: 12) {
            workspace.avatar(of: bot, size: AgentSessionLayout.isPhone ? 40 : 46)
            if AgentSessionLayout.isPhone {
                PhoneSessionSummary(title: bot.name, time: bot.lastMessageAt.map { TimeFormat.formatShortTime($0) } ?? "",
                                    line: phrase.isEmpty ? Self.preview(bot) : phrase,
                                    waiting: pending != nil || work?.waiting == true, history: false, children: bot.unreadCount > 0, menu: bot.row.int("memory_epoch") != nil)
                    .overlay(alignment: .bottomTrailing) {
                        if bot.unreadCount > 0 {
                            Text(bot.unreadCount > 99 ? "99+" : "\(bot.unreadCount)")
                                .font(Theme.font(12, weight: .semibold)).foregroundStyle(Theme.primaryForeground)
                                .padding(.horizontal, 4).frame(minWidth: 18, minHeight: 18)
                                .background(Theme.primary, in: Capsule())
                                .accessibilityLabel("\(bot.unreadCount) 条未读")
                        }
                    }
            } else {
                VStack(alignment: .leading, spacing: 3) {
                    HStack(alignment: .center, spacing: 6) {
                        Text(bot.name).font(typeSize >= .xxLarge ? .callout.weight(.medium) : Theme.font(14, weight: .medium)).lineLimit(1)
                        Spacer(minLength: 4)
                        if bot.row.int("memory_epoch") != nil { Spacer().frame(width: 28) }
                    }
                    HStack(alignment: .center) {
                        Text(phrase.isEmpty ? Self.preview(bot) : phrase).font(typeSize >= .xxLarge ? .footnote : Theme.font(12.5)).foregroundStyle(pending != nil || work?.waiting == true ? Theme.approval : phrase.isEmpty ? Theme.muted : Theme.identityAccent).lineLimit(1)
                        Spacer(minLength: 4)
                        if let date = bot.lastMessageAt {
                            Text(TimeFormat.formatShortTime(date)).font(.caption2.monospacedDigit()).foregroundStyle(Theme.muted).fixedSize()
                        }
                        if bot.unreadCount > 0 {
                            Text(bot.unreadCount > 99 ? "99+" : "\(bot.unreadCount)")
                                .font(.caption2.weight(.semibold).monospacedDigit()).foregroundStyle(Theme.primaryForeground)
                                .frame(minWidth: 18, minHeight: 18).padding(.horizontal, 2)
                                .background(Theme.primary, in: Capsule())
                                .accessibilityLabel("\(bot.unreadCount) 条未读")
                        }
                    }
                }
            }
        }
        .padding(.horizontal, 8).padding(.vertical, 10)
        .overlay(alignment: .bottom) { if !AgentSessionLayout.isPhone { Divider().padding(.leading, 66) } }
        .contentShape(RoundedRectangle(cornerRadius: IOSToneRadius.lg, style: .continuous))
    }

    private var pendingApproval: String? {
        guard AgentSessionLayout.isPhone else { return nil }
        for approval in workspace.approvals where approval.botID == bot.id {
            let item = WaitingItem(approval)
            if nav?.inbox.isDeferred(item) != true { return item.line }
        }
        return nil
    }

    // A snapshot re-evaluates every row; the last message rarely changed and stripping its Markdown takes nine regexes.
    private static let previews = BoundedValueCache<UTF8StringKey, String>(
        countLimit: 128, maxEntryCost: 16_384, maxTotalCost: 256_000
    )

    /// The last message, else the instructions, else 开始一段对话. A task phrase takes precedence.
    private static func preview(_ bot: Bot) -> String {
        if let last = bot.lastMessage, !last.isEmpty {
            let key = UTF8StringKey(last)
            let flat: String
            if let hit = previews.get(key) {
                flat = hit
            } else {
                flat = AttachmentLink.preview(last)
                previews.set(flat, for: key, cost: last.utf8.count)
            }
            if !flat.isEmpty { return flat }
        }
        let instructions = bot.instructions.replacingOccurrences(of: "\n", with: " ").trimmingCharacters(in: .whitespaces)
        return instructions.isEmpty ? "开始一段对话" : instructions
    }
}
